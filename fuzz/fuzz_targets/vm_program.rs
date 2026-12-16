//! Any bytes as a contract: loading and calling it through the real VM host
//! never panics, and a failed call leaves the state exactly as it was.
#![no_main]
use libfuzzer_sys::fuzz_target;
use qwill_contracts::{Address, State};

fuzz_target!(|data: &[u8]| {
    let split = data.first().map_or(0, |b| *b as usize).min(data.len().saturating_sub(1));
    let (input, elf) = data[1.min(data.len())..].split_at(split.min(data.len().saturating_sub(1)));
    let vm = qwill_vm::Vm::new();
    let Ok(program) = vm.load(elf) else { return };
    let mut state = State::default();
    let before = state.clone();
    let outcome = program.call(&mut state, Address([7; 20]), 1, 200_000, input);
    if outcome.result.is_err() {
        assert_eq!(state, before, "a failed call changed state");
    }
});
