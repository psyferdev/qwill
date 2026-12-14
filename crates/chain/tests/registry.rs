//! The contract registry: deploying native and RISC-V contracts, calling them, and
//! what happens when things go wrong.

use qwill_chain::{contract_address, program_code_hash, Error, Registry};
use qwill_contracts::{method, Address, Amount, ManagedToken, Reader, Writer};
use qwill_vm::Vm;

const GAS: u64 = 200_000;
const ADMIN: Address = Address([1; 20]);
const ALICE: Address = Address([2; 20]);

fn deploy_init(admin: Address, supply: Amount) -> Vec<u8> {
    Writer::new()
        .byte(method::DEPLOY)
        .address(admin)
        .amount(supply)
        .finish()
}

fn deploy_token(registry: &mut Registry, salt: u64) -> Address {
    registry
        .deploy_native(
            ADMIN,
            salt,
            "managed_token",
            ManagedToken::dispatch,
            &deploy_init(ADMIN, 1_000),
            0,
            GAS,
        )
        .expect("deploys")
        .address
}

fn balance(registry: &Registry, token: Address, who: Address) -> Amount {
    let input = Writer::new().byte(method::BALANCE_OF).address(who).finish();
    let outcome = registry.dry_run(token, ALICE, 0, GAS, &input).unwrap();
    Reader::new(&outcome.result.expect("query works"))
        .amount()
        .unwrap()
}

fn transfer(to: Address, amount: Amount) -> Vec<u8> {
    Writer::new()
        .byte(method::TRANSFER)
        .address(to)
        .amount(amount)
        .finish()
}

#[test]
fn a_native_contract_deploys_to_the_address_its_code_and_deployer_decide() {
    let mut registry = Registry::default();
    let token = deploy_token(&mut registry, 0);
    assert_eq!(
        token,
        contract_address(ADMIN, 0, &qwill_chain::native_code_hash("managed_token"))
    );
    assert!(registry.contains(token));
    assert_eq!(registry.len(), 1);
    assert_eq!(balance(&registry, token, ADMIN), 1_000);
}

#[test]
fn a_different_salt_makes_a_second_copy() {
    let mut registry = Registry::default();
    let first = deploy_token(&mut registry, 0);
    let second = deploy_token(&mut registry, 1);
    assert_ne!(first, second);
    assert_eq!(registry.len(), 2);
}

#[test]
fn deploying_the_same_thing_twice_is_refused() {
    let mut registry = Registry::default();
    let token = deploy_token(&mut registry, 0);
    let again = registry.deploy_native(
        ADMIN,
        0,
        "managed_token",
        ManagedToken::dispatch,
        &deploy_init(ADMIN, 1_000),
        0,
        GAS,
    );
    assert!(matches!(again, Err(Error::AlreadyDeployed(a)) if a == token));
}

#[test]
fn a_contract_whose_setup_fails_is_not_registered() {
    let mut registry = Registry::default();
    // Truncated setup: the amount is missing.
    let bad = Writer::new().byte(method::DEPLOY).address(ADMIN).finish();
    let result = registry.deploy_native(
        ADMIN,
        0,
        "managed_token",
        ManagedToken::dispatch,
        &bad,
        0,
        GAS,
    );
    assert!(matches!(result, Err(Error::InitFailed { .. })));
    assert!(registry.is_empty());

    // And the address is free to use properly afterwards.
    deploy_token(&mut registry, 0);
    assert_eq!(registry.len(), 1);
}

#[test]
fn calls_change_state_and_report_gas() {
    let mut registry = Registry::default();
    let token = deploy_token(&mut registry, 0);

    let outcome = registry
        .call(token, ADMIN, 1, GAS, &transfer(ALICE, 300))
        .unwrap();
    outcome.result.expect("transfer works");
    assert!(outcome.gas_used > 0);
    assert!(!outcome.events.is_empty(), "a transfer emits an event");
    assert_eq!(balance(&registry, token, ADMIN), 700);
    assert_eq!(balance(&registry, token, ALICE), 300);
}

#[test]
fn a_failed_call_changes_nothing() {
    let mut registry = Registry::default();
    let token = deploy_token(&mut registry, 0);

    // Alice has nothing to send.
    let outcome = registry
        .call(token, ALICE, 1, GAS, &transfer(ADMIN, 5))
        .unwrap();
    assert!(outcome.result.is_err());
    assert!(outcome.events.is_empty());
    assert_eq!(balance(&registry, token, ADMIN), 1_000);
    assert_eq!(balance(&registry, token, ALICE), 0);
}

#[test]
fn a_dry_run_changes_nothing() {
    let mut registry = Registry::default();
    let token = deploy_token(&mut registry, 0);
    let outcome = registry
        .dry_run(token, ADMIN, 1, GAS, &transfer(ALICE, 300))
        .unwrap();
    outcome.result.expect("it would work");
    assert_eq!(balance(&registry, token, ALICE), 0);
}

#[test]
fn calling_a_contract_that_does_not_exist_is_an_error_not_an_outcome() {
    let mut registry = Registry::default();
    let nowhere = Address([9; 20]);
    assert!(matches!(
        registry.call(nowhere, ALICE, 0, GAS, &[]),
        Err(Error::UnknownContract(a)) if a == nowhere
    ));
    assert!(matches!(
        registry.dry_run(nowhere, ALICE, 0, GAS, &[]),
        Err(Error::UnknownContract(_))
    ));
}

#[test]
fn list_shows_each_contract_with_its_code_id() {
    let mut registry = Registry::default();
    let token = deploy_token(&mut registry, 0);
    let listed = registry.list();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, token);
    assert_eq!(listed[0].1, qwill_chain::native_code_hash("managed_token"));
    assert!(listed[0].2 > 0, "a funded token stores something");
}

// ── RISC-V contracts ─────────────────────────────────────────────────────────
// The smallest valid contract: it exports `call` and `memory`, and succeeds.
fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../vm/tests/fixtures/{name}.elf",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn a_vm_contract_deploys_and_runs() {
    let elf = fixture("nothing");
    let mut registry = Registry::default();
    let vm = Vm::new();
    let deployed = registry
        .deploy_program(&vm, ADMIN, 0, &elf, &[], 0, GAS)
        .expect("deploys");
    assert_eq!(
        deployed.address,
        contract_address(ADMIN, 0, &program_code_hash(&elf))
    );
    registry
        .call(deployed.address, ALICE, 1, GAS, &[])
        .unwrap()
        .result
        .expect("runs");
}

#[test]
fn bytes_the_vm_refuses_are_never_registered() {
    let mut registry = Registry::default();
    let result =
        registry.deploy_program(&Vm::new(), ADMIN, 0, b"not a program at all", &[], 0, GAS);
    assert!(matches!(result, Err(Error::BadProgram(_))));
    assert!(registry.is_empty());
}

#[test]
fn a_vm_contract_that_reverts_in_setup_is_not_registered() {
    let elf = fixture("revert7");
    let mut registry = Registry::default();
    let result = registry.deploy_program(&Vm::new(), ADMIN, 0, &elf, &[], 0, GAS);
    assert!(matches!(result, Err(Error::InitFailed { .. })));
    assert!(registry.is_empty());
}
