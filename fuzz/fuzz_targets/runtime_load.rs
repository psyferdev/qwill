//! Any bytes proposed as a runtime: checking it never panics the node.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = qwill_chain::Runtime::load(data);
});
