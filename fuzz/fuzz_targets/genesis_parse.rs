//! Any text: the genesis parser never panics, and a parsed genesis either
//! builds a chain or is refused cleanly.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(genesis) = qwill_chain::Genesis::parse(text) {
            let _ = qwill_chain::Chain::from_genesis(&genesis);
        }
    }
});
