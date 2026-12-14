//! The same world, from inside the RISC-V VM: a RISC-V contract calls a native
//! contract and another RISC-V contract, reads what they return, receives coins and
//! pays them out, through the `qwill` imports.

use qwill_chain::{native_code_hash, Coin, Ledger, Registry};
use qwill_contracts::{Address, Asset, Context, Error as ContractError, Writer};
use qwill_vm::Vm;

const GAS: u64 = 2_000_000;
const ALICE: Address = Address([0xA1; 20]);
const BOB: Address = Address([0xB0; 20]);

/// Command byte, then:
/// 0 target(20) payload..  call target with payload, answer with its output
/// 1 to(20) amount(16)     send this contract's coins to `to`
/// 2                       answer with the coins that came with this call
/// (an empty input is the setup call, and does nothing)
// The forwarder (crates/vm/fixtures/src/bin/forwarder.rs):
//   0 ++ target ++ payload: call target, return its answer (or its code)
//   1 ++ to ++ amount:      send that much of the native coin
//   2:                      return the coins sent with this call
fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../vm/tests/fixtures/{name}.elf",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// `0` add one; `1` read; `2` add one then fail.
fn counter(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
    let n = ctx.get_u128(&[b"n"])?;
    match input.first() {
        None => Ok(Vec::new()),
        Some(0) => {
            ctx.set_u128(&[b"n"], n + 1)?;
            Ok(Vec::new())
        }
        Some(1) => Ok(n.to_be_bytes().to_vec()),
        Some(2) => {
            ctx.set_u128(&[b"n"], n + 1)?;
            Err(ContractError::Reverted { code: 99 })
        }
        _ => Err(ContractError::BadInput),
    }
}

struct Setup {
    registry: Registry,
    counter: Address,
    first: Address,
    second: Address,
}

fn setup() -> Setup {
    let vm = Vm::new();
    let elf = fixture("forwarder");
    let mut registry = Registry::default();
    let counter = registry
        .deploy_native(ALICE, 0, "counter", counter, &[], 0, GAS)
        .unwrap()
        .address;
    let first = registry
        .deploy_program(&vm, ALICE, 0, &elf, &[], 0, GAS)
        .expect("the VM accepts every new import")
        .address;
    let second = registry
        .deploy_program(&vm, ALICE, 1, &elf, &[], 0, GAS)
        .unwrap()
        .address;
    assert_eq!(registry.code_of(counter), Some(native_code_hash("counter")));
    Setup {
        registry,
        counter,
        first,
        second,
    }
}

fn forward(target: Address, payload: &[u8]) -> Vec<u8> {
    let mut input = vec![0];
    input.extend_from_slice(&target.0);
    input.extend_from_slice(payload);
    input
}

fn count(s: &Setup) -> u128 {
    let out = s.registry.dry_run(s.counter, ALICE, 1, GAS, &[1]).unwrap();
    u128::from_be_bytes(out.result.unwrap().try_into().unwrap())
}

#[test]
fn a_vm_contract_calls_a_native_one_and_reads_the_answer() {
    let mut s = setup();
    let done = s
        .registry
        .call(s.first, ALICE, 1, GAS, &forward(s.counter, &[0]))
        .unwrap();
    done.result.expect("forwarded");
    assert_eq!(count(&s), 1);
    let read = s
        .registry
        .call(s.first, ALICE, 1, GAS, &forward(s.counter, &[1]))
        .unwrap();
    assert_eq!(read.result.unwrap(), 1u128.to_be_bytes().to_vec());
}

#[test]
fn vm_calls_vm_calls_native() {
    let mut s = setup();
    // first -> second -> counter, two VM machines deep.
    let inner = forward(s.counter, &[0]);
    let done = s
        .registry
        .call(s.first, ALICE, 1, GAS, &forward(s.second, &inner))
        .unwrap();
    done.result.expect("nested");
    assert_eq!(count(&s), 1);
    // A RISC-V contract calling itself is refused (reentry), and says so by code.
    let me_again = forward(s.first, &forward(s.counter, &[0]));
    let refused = s.registry.call(s.first, ALICE, 1, GAS, &me_again).unwrap();
    assert_eq!(
        refused.result,
        Err(ContractError::Reverted {
            code: ContractError::Reentrant.code()
        })
    );
}

#[test]
fn a_failure_below_a_vm_contract_comes_back_as_its_code_and_is_undone() {
    let mut s = setup();
    let done = s
        .registry
        .call(s.first, ALICE, 1, GAS, &forward(s.counter, &[2]))
        .unwrap();
    assert!(done.result.is_err());
    assert_eq!(count(&s), 0);
}

#[test]
fn a_vm_contract_receives_coins_sees_them_and_pays_them_out() {
    let mut s = setup();
    let mut ledger = Ledger::default();
    ledger.mint_coin(Coin::Native, ALICE, 10_000).unwrap();

    let seen = s
        .registry
        .call_tx(
            &mut ledger,
            s.first,
            ALICE,
            &[(Asset::NATIVE, 900)],
            1,
            GAS,
            &[2],
        )
        .unwrap()
        .result
        .unwrap();
    let mut expected = 0u64.to_be_bytes().to_vec(); // asset 0: the native coin
    expected.extend_from_slice(&900u128.to_be_bytes());
    assert_eq!(seen, expected, "value_read gives asset then amount");
    assert_eq!(ledger.balance_of(Coin::Native, s.first), 900);

    let mut pay = vec![1];
    pay.extend_from_slice(&BOB.0);
    pay.extend_from_slice(&250u128.to_be_bytes());
    s.registry
        .call_tx(&mut ledger, s.first, ALICE, &[], 1, GAS, &pay)
        .unwrap()
        .result
        .expect("pays");
    assert_eq!(ledger.balance_of(Coin::Native, BOB), 250);
    assert_eq!(ledger.balance_of(Coin::Native, s.first), 650);

    // Paying more than it holds stops the contract (a host refusal, not a code).
    let mut too_much = vec![1];
    too_much.extend_from_slice(&BOB.0);
    too_much.extend_from_slice(&1_000u128.to_be_bytes());
    let failed = s
        .registry
        .call_tx(&mut ledger, s.first, ALICE, &[], 1, GAS, &too_much)
        .unwrap();
    assert!(matches!(
        failed.result,
        Err(ContractError::InsufficientBalance { .. })
    ));
    assert_eq!(ledger.balance_of(Coin::Native, s.first), 650);
    let _ = Writer::new();
}
