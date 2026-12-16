//! Any text: a corrupt journal file is refused, never a panic at start-up.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = qwill_chain::journal::parse(text);
    }
});
