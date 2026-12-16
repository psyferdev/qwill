//! Any call data to the built-in contracts, in sequence: no panics, and a
//! failed call never changes state.
#![no_main]
use libfuzzer_sys::fuzz_target;
use qwill_contracts::{Address, ManagedToken, Media, Spaces, State, Streams};

fuzz_target!(|data: &[u8]| {
    let mut state = State::default();
    // Split into calls on 0xFF bytes; the first byte of each picks the
    // contract and the caller.
    for (i, call) in data.split(|b| *b == 0xFF).take(16).enumerate() {
        let Some((&pick, input)) = call.split_first() else { continue };
        let caller = Address([pick >> 4; 20]);
        let before = state.clone();
        let outcome = state.call(caller, i as u64, 1_000_000, |ctx| match pick % 4 {
            0 => ManagedToken::dispatch(ctx, input),
            1 => Spaces::dispatch(ctx, input),
            2 => Streams::dispatch(ctx, input),
            _ => Media::dispatch(ctx, input),
        });
        if outcome.result.is_err() {
            assert_eq!(state, before, "a failed call changed state");
        }
    }
});
