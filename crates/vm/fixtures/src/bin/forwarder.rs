//! A contract that talks to the world:
//! - `0` ++ target (20) ++ payload: call `target` with `payload`, return what
//!   it returns (or fail with its code).
//! - `1` ++ to (20) ++ amount (16, big-endian): send that much of the native
//!   coin (asset 0).
//! - `2`: return the coins sent with this call.
//! - anything else: fail with code 13.
#![no_std]
#![no_main]
use qwill_vm_fixtures::{addr, input, nr, output, sys, value_bytes};

extern crate alloc;
use alloc::vec;

#[no_mangle]
pub extern "C" fn call() -> i32 {
    let input = input();
    match input.first() {
        None => 0,
        Some(0) => {
            let (target, payload) = (&input[1..21], &input[21..]);
            let code = sys(
                nr::CALL,
                &[addr(target.as_ptr()), addr(payload.as_ptr()), payload.len() as u64, 0, 0, 0, 0],
            );
            if code != 0 {
                return code as i32;
            }
            let mut back = vec![0u8; sys(nr::RETURN_LEN, &[]) as usize];
            sys(nr::RETURN_READ, &[addr(back.as_mut_ptr())]);
            output(&back);
            0
        }
        Some(1) => {
            sys(nr::TRANSFER, &[addr(input[1..21].as_ptr()), 0, addr(input[21..37].as_ptr())]);
            0
        }
        Some(2) => {
            output(&value_bytes());
            0
        }
        Some(_) => 13,
    }
}
