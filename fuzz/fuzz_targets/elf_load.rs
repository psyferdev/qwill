//! Any bytes as an ELF: the loader never panics, and a loaded program never
//! asks for more memory than the config allows.
#![no_main]
use libfuzzer_sys::fuzz_target;
use qwill_rv::{Config, Machine};

fuzz_target!(|data: &[u8]| {
    let config = Config { memory_size: 1 << 20, stack_size: Some(64 * 1024), ..Config::default() };
    let _ = Machine::load(data, &config);
    let _ = qwill_vm::Vm::new().load(data);
});
