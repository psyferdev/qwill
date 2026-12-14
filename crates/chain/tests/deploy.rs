//! Deploying a contract by transaction, and calling a real compiled RISC-V
//! contract through the whole transaction path.
//!
//! Dev notes:
//! - The contracts are the committed fixtures in `crates/vm/tests/fixtures`
//!   (rebuild them with `crates/vm/fixtures/build.sh`), so every test runs on
//!   any machine, no RISC-V toolchain needed.

use qwill_chain::{
    contract_address, program_code_hash, Body, Config, Devnet, SlotResult, TxKind, TxOutcome,
    TxReport, MAX_TX_GAS,
};
use qwill_contracts::{method, Reader, Writer};

fn steady() -> Config {
    Config {
        flaky: false,
        traffic: false,
        ..Config::default()
    }
}

/// The smallest valid contract: it exports `call` and `memory`, and succeeds.
fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../vm/tests/fixtures/{name}.elf",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn do_nothing() -> Vec<u8> {
    fixture("nothing")
}

fn deploy(elf: Vec<u8>, salt: u64) -> Body {
    Body::Deploy {
        salt,
        gas_limit: 200_000,
        code: elf,
        init: Vec::new(),
    }
}

/// Plays slots until `alice`'s deploy shows up in a final block, and returns
/// its report.
fn play_until_deployed(net: &mut Devnet) -> TxReport {
    for _ in 0..12 {
        if let SlotResult::Finalized(done) = net.step().result {
            if let Some(tx) = done
                .txs
                .into_iter()
                .find(|tx| matches!(tx.kind, TxKind::Deploy { .. }))
            {
                return tx;
            }
        }
    }
    panic!("the deploy never made it into a block");
}

#[test]
fn a_deploy_transaction_puts_a_vm_contract_on_the_chain() {
    let mut net = Devnet::new(&steady()).unwrap();
    let before = net.chain().contracts.len();
    let elf = do_nothing();
    let alice = net.submit_as("alice", deploy(elf.clone(), 0)).unwrap();

    let tx = play_until_deployed(&mut net);
    assert_eq!(tx.kind, TxKind::Deploy { bytes: elf.len() });
    let TxOutcome::Deployed { contract, .. } = tx.outcome else {
        panic!("not deployed: {:?}", tx.outcome);
    };
    assert_eq!(
        contract,
        contract_address(alice, 0, &program_code_hash(&elf))
    );
    assert!(net.chain().contracts.contains(contract));
    assert_eq!(net.chain().contracts.len(), before + 1);
}

#[test]
fn the_same_contract_cannot_be_deployed_twice_by_one_account_with_one_salt() {
    let mut net = Devnet::new(&steady()).unwrap();
    let elf = do_nothing();
    net.submit_as("alice", deploy(elf.clone(), 0)).unwrap();
    net.submit_as("alice", deploy(elf.clone(), 0)).unwrap();
    // A different salt is a different address, so it works.
    net.submit_as("alice", deploy(elf, 1)).unwrap();

    let mut outcomes = Vec::new();
    for _ in 0..12 {
        if let SlotResult::Finalized(done) = net.step().result {
            outcomes.extend(
                done.txs
                    .into_iter()
                    .filter(|tx| matches!(tx.kind, TxKind::Deploy { .. }))
                    .map(|tx| tx.outcome),
            );
        }
    }
    assert_eq!(outcomes.len(), 3);
    assert!(matches!(outcomes[0], TxOutcome::Deployed { .. }));
    assert!(
        matches!(&outcomes[1], TxOutcome::Failed { reason, .. } if reason.contains("already deployed")),
        "{:?}",
        outcomes[1]
    );
    assert!(matches!(outcomes[2], TxOutcome::Deployed { .. }));
}

#[test]
fn bytes_the_vm_refuses_fail_and_register_nothing() {
    let mut net = Devnet::new(&steady()).unwrap();
    let before = net.chain().contracts.len();
    net.submit_as("alice", deploy(b"not elf at all".to_vec(), 0))
        .unwrap();

    let tx = play_until_deployed(&mut net);
    assert!(
        matches!(&tx.outcome, TxOutcome::Failed { reason, .. } if reason.contains("refused")),
        "{:?}",
        tx.outcome
    );
    assert_eq!(net.chain().contracts.len(), before);
}

#[test]
fn a_setup_call_that_fails_registers_nothing_but_still_costs_gas() {
    let elf = fixture("revert7");
    let mut net = Devnet::new(&steady()).unwrap();
    let before = net.chain().contracts.len();
    net.submit_as("alice", deploy(elf, 0)).unwrap();

    let tx = play_until_deployed(&mut net);
    match tx.outcome {
        TxOutcome::Failed { reason, gas_used } => {
            assert!(reason.contains("setup"), "{reason}");
            assert!(gas_used > 0, "a failed setup is not free");
        }
        other => panic!("expected a failure, got {other:?}"),
    }
    assert_eq!(net.chain().contracts.len(), before);
}

// ── A real compiled contract ─────────────────────────────────────────

#[test]
fn the_compiled_token_guest_deploys_and_runs_through_transactions() {
    let elf = fixture("managed_token");
    let mut net = Devnet::new(&steady()).unwrap();
    let alice = net.address_of("alice").unwrap();
    let bob = net.address_of("bob").unwrap();

    // Deploy the real guest, handing all 1,000 of its tokens to alice.
    let init = Writer::new()
        .byte(method::DEPLOY)
        .address(alice)
        .amount(1_000)
        .finish();
    let body = Body::Deploy {
        salt: 0,
        gas_limit: MAX_TX_GAS,
        code: elf,
        init,
    };
    net.submit_as("alice", body).unwrap();
    let TxOutcome::Deployed { contract, .. } = play_until_deployed(&mut net).outcome else {
        panic!("the compiled guest did not deploy");
    };
    assert!(net.chain().contracts.is_program(contract));

    // Call it like anyone would: alice sends 25 tokens to bob.
    let input = Writer::new()
        .byte(method::TRANSFER)
        .address(bob)
        .amount(25)
        .finish();
    net.submit_as(
        "alice",
        Body::Call {
            contract,
            gas_limit: 200_000,
            input,
        },
    )
    .unwrap();
    let mut called = None;
    for _ in 0..12 {
        if let SlotResult::Finalized(done) = net.step().result {
            called = done
                .txs
                .into_iter()
                .find(|tx| matches!(tx.kind, TxKind::Call { .. }));
            if called.is_some() {
                break;
            }
        }
    }
    let called = called.expect("the call made it into a block");
    assert!(matches!(called.outcome, TxOutcome::Ok { .. }), "{called:?}");

    let balance = |who| {
        let input = Writer::new().byte(method::BALANCE_OF).address(who).finish();
        let outcome = net
            .chain()
            .contracts
            .dry_run(contract, who, net.chain().next_slot(), 200_000, &input)
            .unwrap();
        Reader::new(&outcome.result.unwrap()).amount().unwrap()
    };
    assert_eq!(balance(bob), 25);
    assert_eq!(balance(alice), 975);
}
