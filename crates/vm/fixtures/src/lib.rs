//! Shared helpers for the fixture contracts: raw ecalls, no `Context`, so the
//! tests can poke every corner of the interface (bad pointers included).
#![no_std]

extern crate alloc;

pub use qwill_contracts::sys::{addr, ecall, exit};
pub use qwill_contracts::syscall as nr;

use alloc::vec;
use alloc::vec::Vec;

/// An ecall with up to seven arguments.
pub fn sys(n: u64, args: &[u64]) -> u64 {
    let mut a = [0u64; 7];
    a[..args.len()].copy_from_slice(args);
    // SAFETY: the fixtures pass pointers into their own memory, except where a
    // test deliberately passes a bad one to see the VM refuse it.
    unsafe { ecall(n, a) }
}

/// The call data.
pub fn input() -> Vec<u8> {
    let mut buf = vec![0u8; sys(nr::INPUT_LEN, &[]) as usize];
    sys(nr::INPUT_READ, &[addr(buf.as_mut_ptr())]);
    buf
}

/// Set the return value.
pub fn output(bytes: &[u8]) {
    sys(nr::OUTPUT_WRITE, &[addr(bytes.as_ptr()), bytes.len() as u64]);
}

/// The coins sent with this call, in the 24-bytes-each wire layout.
pub fn value_bytes() -> Vec<u8> {
    let mut buf = vec![0u8; sys(nr::VALUE_COUNT, &[]) as usize * nr::VALUE_ITEM_LEN];
    sys(nr::VALUE_READ, &[addr(buf.as_mut_ptr())]);
    buf
}
