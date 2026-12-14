//! Host tests: the VM against small contracts compiled to RISC-V.
//!
//! Dev notes:
//! - The contracts live in `crates/vm/fixtures` (Rust, built for
//!   `riscv64im-unknown-none-elf`) and are committed as ELF files in
//!   `tests/fixtures`, so these tests need no RISC-V toolchain. Rebuild them
//!   with `crates/vm/fixtures/build.sh`.
//! - `toolbox` is one contract that does a different thing depending on the
//!   first byte of its call data (the "op"); the table is at the top of
//!   `fixtures/src/bin/toolbox.rs`. It talks to the VM with raw ecalls, so
//!   each test checks exactly one rule of the interface.

use qwill_contracts::{gas, Address, Error, Event, Outcome, State};
use qwill_vm::{LoadError, Program, MAX_INPUT_LEN, MAX_PROGRAM_LEN};

const GAS: u64 = 1_000_000;

// ── Helpers ─────────────────────────────────────────────────────────────

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/{name}.elf", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn load_bytes(elf: &[u8]) -> Result<Program, LoadError> {
    qwill_vm::Vm::new().load(elf)
}

fn toolbox() -> Program {
    load_bytes(&fixture("toolbox")).expect("toolbox loads")
}

/// Runs the toolbox with `op` and `args` against `state`.
fn run(state: &mut State, op: u8, args: &[u8]) -> Outcome<Vec<u8>> {
    let mut input = vec![op];
    input.extend_from_slice(args);
    toolbox().call(state, alice(), 5, GAS, &input)
}

fn alice() -> Address {
    Address::from_byte(0xA1)
}

fn code(outcome: &Outcome<Vec<u8>>) -> Option<u8> {
    outcome.result.as_ref().err().map(Error::code)
}

// ── Calling ─────────────────────────────────────────────────────────────

#[test]
fn echo_returns_the_input() {
    let outcome = run(&mut State::default(), 0, b"hello");
    assert_eq!(outcome.result, Ok(b"hello".to_vec()));
}

#[test]
fn the_contract_sees_its_caller_and_slot() {
    let mut state = State::default();
    assert_eq!(run(&mut state, 6, &[]).result, Ok(alice().0.to_vec()));
    let slot = run(&mut state, 7, &[]).result.unwrap();
    assert_eq!(u64::from_le_bytes(slot.try_into().unwrap()), 5);
}

#[test]
fn a_returned_code_becomes_reverted() {
    let outcome = run(&mut State::default(), 11, &[13]);
    assert_eq!(outcome.result, Err(Error::Reverted { code: 13 }));
}

#[test]
fn codes_the_vm_does_not_define_are_traps() {
    assert_eq!(code(&run(&mut State::default(), 14, &[])), Some(15));
    assert_eq!(code(&run(&mut State::default(), 15, &[])), Some(15));
}

#[test]
fn call_data_over_the_limit_is_refused_before_running() {
    let outcome = toolbox().call(
        &mut State::default(),
        alice(),
        0,
        GAS,
        &vec![0; MAX_INPUT_LEN + 1],
    );
    assert_eq!(outcome.result, Err(Error::BadInput));
    assert_eq!(outcome.gas_used, 0);
}

#[test]
fn every_call_gets_a_fresh_machine() {
    // Op 20 counts calls in a static. If memory were reused, the second call
    // would see 2.
    let mut state = State::default();
    for _ in 0..3 {
        assert_eq!(run(&mut state, 20, &[]).result, Ok(vec![1, 0, 0, 0]));
    }
}

// ── Storage ─────────────────────────────────────────────────────────────

#[test]
fn storage_roundtrip() {
    let mut state = State::default();
    assert_eq!(run(&mut state, 1, &[7, 1, 2, 3]).result, Ok(vec![]));
    assert_eq!(state.len(), 1);
    assert_eq!(run(&mut state, 2, &[7, 64]).result, Ok(vec![1, 2, 3]));

    assert_eq!(run(&mut state, 3, &[7]).result, Ok(vec![]));
    assert!(state.is_empty());
    assert_eq!(code(&run(&mut state, 2, &[7, 64])), Some(16)); // Reverted
    assert_eq!(
        run(&mut state, 2, &[7, 64]).result,
        Err(Error::Reverted { code: 50 }) // missing
    );
}

#[test]
fn a_value_bigger_than_the_buffer_reports_it_does_not_fit() {
    let mut state = State::default();
    run(&mut state, 1, &[7, 1, 2, 3, 4, 5, 6]).result.unwrap();
    assert_eq!(
        run(&mut state, 2, &[7, 4]).result,
        Err(Error::Reverted { code: 51 })
    );
}

#[test]
fn a_failed_call_changes_nothing() {
    let mut state = State::default();
    let outcome = run(&mut state, 4, &[7, 9, 9]); // sets, then fails with 77
    assert_eq!(outcome.result, Err(Error::Reverted { code: 77 }));
    assert!(state.is_empty());
    assert!(outcome.events.is_empty());
}

#[test]
fn a_value_over_the_limit_is_refused() {
    let mut args = vec![7, 0];
    args.extend_from_slice(&[0xEE; 65]);
    let outcome = run(&mut State::default(), 1, &args);
    assert_eq!(outcome.result, Err(Error::ValueTooLarge));
}

#[test]
fn a_key_over_the_limit_is_refused() {
    assert_eq!(
        run(&mut State::default(), 17, &[]).result,
        Err(Error::BadInput)
    );
}

#[test]
fn output_over_the_limit_is_refused() {
    assert_eq!(
        run(&mut State::default(), 16, &[]).result,
        Err(Error::ValueTooLarge)
    );
}

#[test]
fn dry_run_shows_the_result_but_keeps_nothing() {
    let program = toolbox();
    let mut state = State::default();
    let preview = program.dry_run(&state, alice(), 0, GAS, &[1, 7, 42]);
    assert!(preview.result.is_ok());
    assert!(preview.gas_used > 0);
    assert!(state.is_empty());

    let real = program.call(&mut state, alice(), 0, GAS, &[1, 7, 42]);
    assert_eq!(real.gas_used, preview.gas_used);
    assert_eq!(state.len(), 1);
}

// ── Events ──────────────────────────────────────────────────────────────

#[test]
fn a_contract_can_emit_an_event() {
    let event = Event::Paused {
        account: Address::from_byte(9),
    };
    let outcome = run(&mut State::default(), 5, &event.encode());
    assert!(outcome.result.is_ok());
    assert_eq!(outcome.events, vec![event]);
}

#[test]
fn a_contract_cannot_emit_garbage() {
    let outcome = run(&mut State::default(), 5, &[200, 1, 2]);
    assert_eq!(outcome.result, Err(Error::BadInput));
    assert!(outcome.events.is_empty());
}

// ── Gas ─────────────────────────────────────────────────────────────────

#[test]
fn an_endless_loop_runs_out_of_gas_and_pays_all_of_it() {
    let outcome = run_with_gas(8, &[], 10_000);
    assert_eq!(outcome.result, Err(Error::OutOfGas));
    assert_eq!(outcome.gas_used, 10_000);
}

#[test]
fn gas_is_one_pool_and_exact() {
    // Find what a set costs, then check the boundary on both sides: that much
    // gas succeeds, one less does not. This only holds if instruction fuel and
    // storage gas are really drawn from the same budget.
    let used = run_with_gas(1, &[7, 1, 2, 3], GAS).gas_used;
    assert!(used > gas::WRITE, "storage gas is part of the total");

    let exact = run_with_gas(1, &[7, 1, 2, 3], used);
    assert!(exact.result.is_ok(), "exactly enough gas succeeds");
    assert_eq!(exact.gas_used, used);

    let short = run_with_gas(1, &[7, 1, 2, 3], used - 1);
    assert_eq!(short.result, Err(Error::OutOfGas));
    assert_eq!(short.gas_used, used - 1);
}

#[test]
fn a_limit_below_the_first_instructions_still_pays_all_of_it() {
    // The machine stops before an instruction it cannot afford, without
    // charging for it. The VM must still bill the whole limit, as a native
    // call does.
    let outcome = run_with_gas(1, &[7, 1, 2, 3], 3);
    assert_eq!(outcome.result, Err(Error::OutOfGas));
    assert_eq!(outcome.gas_used, 3);
}

#[test]
fn gas_is_the_same_every_time() {
    let first = run_with_gas(1, &[7, 1, 2, 3], GAS).gas_used;
    for _ in 0..5 {
        assert_eq!(run_with_gas(1, &[7, 1, 2, 3], GAS).gas_used, first);
    }
}

fn run_with_gas(op: u8, args: &[u8], gas_limit: u64) -> Outcome<Vec<u8>> {
    let mut input = vec![op];
    input.extend_from_slice(args);
    toolbox().call(&mut State::default(), alice(), 0, gas_limit, &input)
}

// ── Crashes ─────────────────────────────────────────────────────────────

#[test]
fn a_crash_is_a_trap_and_still_costs_gas() {
    let outcome = run(&mut State::default(), 9, &[]);
    assert_eq!(outcome.result, Err(Error::Trap));
    assert!(outcome.gas_used > 0);
}

#[test]
fn a_pointer_outside_memory_is_a_trap() {
    assert_eq!(run(&mut State::default(), 10, &[]).result, Err(Error::Trap));
}

#[test]
fn endless_recursion_hits_the_stack_guard_and_is_a_trap() {
    let outcome = run(&mut State::default(), 13, &[]);
    assert_eq!(outcome.result, Err(Error::Trap));
    assert!(outcome.gas_used < GAS, "stopped by the guard, not by gas");
}

#[test]
fn the_stack_guard_page_is_never_readable() {
    assert_eq!(run(&mut State::default(), 21, &[]).result, Err(Error::Trap));
}

#[test]
fn the_heap_is_capped_by_memory() {
    // 4 MiB of memory, minus the program and the 256 KiB stack.
    let small = run(&mut State::default(), 12, &[10]).result.unwrap();
    assert_eq!(i32::from_le_bytes(small.try_into().unwrap()), 1); // 640 KiB: fine
    let big = run(&mut State::default(), 12, &[100]).result.unwrap();
    assert_eq!(i32::from_le_bytes(big.try_into().unwrap()), -1); // 6.4 MiB: refused
}

#[test]
fn an_ecall_outside_the_interface_is_a_trap() {
    assert_eq!(run(&mut State::default(), 18, &[]).result, Err(Error::Trap));
}

#[test]
fn the_host_cannot_be_made_to_write_over_code() {
    assert_eq!(
        run(&mut State::default(), 19, &[1, 2, 3]).result,
        Err(Error::Trap)
    );
}

// ── What load refuses ───────────────────────────────────────────────────
// (The ELF checks themselves are tested in qwill-rv; these check the VM
// passes them on.)

#[test]
fn bytes_that_are_not_a_program_are_refused() {
    assert!(matches!(
        load_bytes(b"\0asm\x01\0\0\0 a elf module is not a program"),
        Err(LoadError::Invalid(qwill_rv::LoadError::NotElf))
    ));
}

#[test]
fn a_program_with_writable_code_is_refused() {
    let mut elf = fixture("nothing");
    let phoff = u64::from_le_bytes(elf[32..40].try_into().unwrap()) as usize;
    let phnum = u16::from_le_bytes(elf[56..58].try_into().unwrap()) as usize;
    let code = (0..phnum)
        .map(|i| phoff + i * 56)
        .find(|&o| elf[o..o + 4] == [1, 0, 0, 0] && elf[o + 4] & 1 == 1)
        .unwrap();
    elf[code + 4] |= 2;
    assert!(matches!(
        load_bytes(&elf),
        Err(LoadError::Invalid(qwill_rv::LoadError::WritableCode { .. }))
    ));
}

#[test]
fn a_contract_that_is_too_big_is_refused() {
    let mut elf = fixture("nothing");
    elf.resize(MAX_PROGRAM_LEN + 1, 0);
    assert!(matches!(load_bytes(&elf), Err(LoadError::TooBig { .. })));
}

#[test]
fn every_fixture_loads() {
    for name in [
        "toolbox",
        "nothing",
        "revert7",
        "echo",
        "forwarder",
        "managed_token",
        "tip_jar",
    ] {
        load_bytes(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

// ── The ABI manifest ────────────────────────────────────────────────────

#[test]
fn a_contract_built_with_the_macro_carries_its_abi() {
    let abi = qwill_vm::abi_of(&fixture("tip_jar")).expect("tip jar has a manifest");
    assert!(abi.starts_with('{') && abi.ends_with('}'), "{abi}");
    assert!(abi.contains("\"name\":\"TipJar\""), "{abi}");
    assert!(abi.contains("Tipped"), "{abi}");
    // Hand-written contracts have none, and that is fine.
    assert_eq!(qwill_vm::abi_of(&fixture("toolbox")), None);
    assert_eq!(qwill_vm::abi_of(b"not a program"), None);
}

#[test]
fn the_abi_reader_survives_any_bytes() {
    let good = fixture("tip_jar");
    for i in 0..good.len().min(4096) {
        for v in [0x00, 0xff, good[i] ^ 0x80] {
            let mut e = good.clone();
            e[i] = v;
            let _ = qwill_vm::abi_of(&e);
        }
    }
    // The section table lives at the end of the file: corrupt it too.
    let shoff = u64::from_le_bytes(good[40..48].try_into().unwrap()) as usize;
    for i in shoff..good.len() {
        let mut e = good.clone();
        e[i] = 0xff;
        let _ = qwill_vm::abi_of(&e);
    }
}
