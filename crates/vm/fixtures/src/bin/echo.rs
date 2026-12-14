//! No input: succeed. First byte 9: fail with code 16. Otherwise return the
//! coins sent with the call.
#![no_std]
#![no_main]
use qwill_vm_fixtures::{input, output, value_bytes};

#[no_mangle]
pub extern "C" fn call() -> i32 {
    let input = input();
    match input.first() {
        None => 0,
        Some(9) => 16,
        Some(_) => {
            output(&value_bytes());
            0
        }
    }
}
