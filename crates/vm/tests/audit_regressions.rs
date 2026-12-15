//! Regression tests for the December 2026 security review (QW-08).

use qwill_contracts::{Address, Error, State};
use qwill_vm::{MACHINE_GAS, MACHINE_GAS_PER_KIB};

fn toolbox() -> (Vec<u8>, qwill_vm::Program) {
    let path = format!("{}/tests/fixtures/toolbox.elf", env!("CARGO_MANIFEST_DIR"));
    let elf = std::fs::read(path).unwrap();
    let program = qwill_vm::Vm::new().load(&elf).unwrap();
    (elf, program)
}

#[test]
fn qw08_every_run_pays_for_its_fresh_machine() {
    let (elf, program) = toolbox();
    let start = MACHINE_GAS + MACHINE_GAS_PER_KIB * (elf.len() as u64).div_ceil(1024);
    let who = Address::from_byte(0xA1);
    // Echo: almost no instructions, so nearly all of its gas is the machine.
    let done = program.call(&mut State::default(), who, 0, 1_000_000, &[0, 1, 2]);
    assert_eq!(done.result, Ok(vec![1, 2]));
    assert!(done.gas_used > start);
    // A call that cannot pay for the machine stops before one is made.
    let short = program.call(&mut State::default(), who, 0, start - 1, &[0, 1, 2]);
    assert_eq!(short.result, Err(Error::OutOfGas));
    assert_eq!(short.gas_used, start - 1);
}
