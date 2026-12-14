//! `ManagedToken` as a VM contract: the same code as the native one, compiled
//! for RV64IM. The whole contract is the one function below.
//!
//! Dev notes:
//! - `qwill_contracts::run` reads the call data from the host, hands it to
//!   `ManagedToken::dispatch`, and reports the result. Nothing else is needed.
//! - The function is named `call` because the runtime's `_start` calls it.
//! - To make a different contract, replace `ManagedToken` with your own type
//!   that has the same `dispatch(ctx, input)` function (or use `#[contract]`
//!   from `qwill-sdk`, which writes this for you; see guests/tip-jar).
#![no_std]
#![no_main]

use qwill_contracts::ManagedToken;

#[no_mangle]
pub extern "C" fn call() -> i32 {
    qwill_contracts::run(ManagedToken::dispatch)
}
