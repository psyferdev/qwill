//! One contract that does a different thing depending on the first byte of
//! its call data (the "op"). The VM tests drive it to check each rule of the
//! interface, using raw ecalls so nothing in between can hide a mistake.
//!
//! | op | does                                                               |
//! |----|--------------------------------------------------------------------|
//! |  0 | echo: returns the call data after the op byte                      |
//! |  1 | set: key = byte 1, value = bytes 2..                               |
//! |  2 | get: key = byte 1, buffer size = byte 2; returns the value, or     |
//! |    |      fails with 50 (missing) or 51 (does not fit)                  |
//! |  3 | delete: key = byte 1                                               |
//! |  4 | set (as op 1), then fail with code 77                              |
//! |  5 | emit: event bytes = bytes 1..                                      |
//! |  6 | returns the caller's 20 bytes                                      |
//! |  7 | returns the slot as 8 little-endian bytes                          |
//! |  8 | loops forever                                                      |
//! |  9 | panics                                                             |
//! | 10 | OUTPUT_WRITE with a pointer outside memory                         |
//! | 11 | returns byte 1 as its result code                                  |
//! | 12 | tries to allocate byte 1 × 64 KiB; returns 1 (got it) or -1, as i32 |
//! | 13 | recurses forever                                                   |
//! | 14 | returns -1                                                         |
//! | 15 | returns 256                                                        |
//! | 16 | OUTPUT_WRITE with a length over the limit                          |
//! | 17 | STORAGE_GET with a key length over the limit                       |
//! | 18 | an ecall number that does not exist                                |
//! | 19 | asks the host to write the input over its own code                 |
//! | 20 | counts calls in a static; returns the count (always 1)             |
//! | 21 | reads from the stack guard page                                    |
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use qwill_vm_fixtures::{addr, input, nr, output, sys};

static CALLS: AtomicU32 = AtomicU32::new(0);

#[inline(never)]
#[allow(unconditional_recursion)]
fn recurse(depth: u64) -> u64 {
    // Keep a value live across the call so it can't become a loop.
    let below = recurse(core::hint::black_box(depth + 1));
    core::hint::black_box(below) + depth
}

#[no_mangle]
pub extern "C" fn call() -> i32 {
    let input = input();
    let op = input[0];
    let rest = &input[1..];
    match op {
        0 => output(rest),
        1 | 4 => {
            let (key, value) = (&rest[..1], &rest[1..]);
            sys(nr::STORAGE_SET, &[addr(key.as_ptr()), 1, addr(value.as_ptr()), value.len() as u64]);
            if op == 4 {
                return 77;
            }
        }
        2 => {
            let mut buf = [0u8; 512];
            let cap = u64::from(rest[1]);
            let got = sys(nr::STORAGE_GET, &[addr(rest.as_ptr()), 1, addr(buf.as_mut_ptr()), cap]);
            match got {
                nr::MISSING => return 50,
                nr::TOO_BIG => return 51,
                n => output(&buf[..n as usize]),
            }
        }
        3 => {
            sys(nr::STORAGE_DELETE, &[addr(rest.as_ptr()), 1]);
        }
        5 => {
            sys(nr::EMIT, &[addr(rest.as_ptr()), rest.len() as u64]);
        }
        6 => {
            let mut who = [0u8; 20];
            sys(nr::CALLER, &[addr(who.as_mut_ptr())]);
            output(&who);
        }
        7 => output(&sys(nr::SLOT, &[]).to_le_bytes()),
        8 => {
            #[allow(clippy::empty_loop)]
            loop {}
        }
        9 => panic!("on purpose"),
        10 => {
            sys(nr::OUTPUT_WRITE, &[0xffff_fff0, 100]);
        }
        11 => return i32::from(rest[0]),
        12 => {
            let mut v: Vec<u8> = Vec::new();
            let got = match v.try_reserve_exact(usize::from(rest[0]) * 64 * 1024) {
                Ok(()) => {
                    v.push(1);
                    1i32
                }
                Err(_) => -1,
            };
            output(&got.to_le_bytes());
        }
        13 => return recurse(0) as i32,
        14 => return -1,
        15 => return 256,
        16 => {
            sys(nr::OUTPUT_WRITE, &[addr(input.as_ptr()), 2000]);
        }
        17 => {
            let buf = [0u8; 700];
            sys(nr::STORAGE_GET, &[addr(buf.as_ptr()), 600, addr(buf.as_ptr()), 64]);
        }
        18 => {
            sys(999, &[]);
        }
        19 => {
            sys(nr::INPUT_READ, &[call as extern "C" fn() -> i32 as usize as u64]);
        }
        20 => {
            // No atomic read-modify-write without the A extension; one thread anyway.
            let n = CALLS.load(Ordering::Relaxed) + 1;
            CALLS.store(n, Ordering::Relaxed);
            output(&n.to_le_bytes());
        }
        21 => {
            let mut sp: u64 = 0;
            sp = core::hint::black_box(sp) + (&sp as *const u64 as u64);
            let top = (sp + 4095) & !4095;
            let guard = top - nr::STACK_SIZE - 8;
            // SAFETY: deliberately bad; the VM must stop us.
            let v = unsafe { core::ptr::read_volatile(guard as *const u64) };
            output(&v.to_le_bytes());
        }
        _ => {}
    }
    0
}
