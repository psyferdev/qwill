//! The contract ⇄ VM interface: one numbered `ecall` per operation.
//!
//! A contract is an RV64IM program. To ask the VM for something it puts the
//! call number in `a7`, the arguments in `a0..a6`, and runs `ecall`. Results
//! come back in `a0`. Pointers are addresses in the contract's own memory; the
//! VM checks every one before touching it.
//!
//! This table is shared by both sides: `qwill-vm` (the host) and the guest
//! build of this crate (`guest.rs`). Change a number and every deployed
//! contract breaks, so: **never renumber, only append.**
//!
//! | #  | Name             | Arguments                                    | Returns (a0)                         |
//! |----|------------------|----------------------------------------------|--------------------------------------|
//! |  0 | `EXIT`           | code                                         | (does not return)                    |
//! |  1 | `CALLER`         | out (20 bytes)                               |                                      |
//! |  2 | `SLOT`           |                                              | the chain slot                       |
//! |  3 | `INPUT_LEN`      |                                              | length of the call data              |
//! |  4 | `INPUT_READ`     | out                                          |                                      |
//! |  5 | `OUTPUT_WRITE`   | ptr, len                                     |                                      |
//! |  6 | `STORAGE_GET`    | key, key_len, out, cap                       | length, `MISSING` or `TOO_BIG`       |
//! |  7 | `STORAGE_SET`    | key, key_len, value, value_len               |                                      |
//! |  8 | `STORAGE_DELETE` | key, key_len                                 |                                      |
//! |  9 | `EMIT`           | ptr, len (an encoded `Event`)                |                                      |
//! | 10 | `ME`             | out (20 bytes)                               |                                      |
//! | 11 | `ORIGIN`         | out (20 bytes)                               |                                      |
//! | 12 | `VALUE_COUNT`    |                                              | coins sent with this call            |
//! | 13 | `VALUE_READ`     | out (24 bytes per coin)                      |                                      |
//! | 14 | `BALANCE`        | who, asset, out (16 bytes, big-endian)       |                                      |
//! | 15 | `TRANSFER`       | to, asset, amount (16 bytes, big-endian)     |                                      |
//! | 16 | `CALL`           | contract, input, input_len, gas, value, value_count, read_only | 0 or the callee's error code |
//! | 17 | `RETURN_LEN`     |                                              | length of what the last call returned|
//! | 18 | `RETURN_READ`    | out                                          |                                      |
//! | 19 | `DEPLOY`         | args (a [`DeployArgs`] in memory)            | 0 or an error code                   |
//! | 20 | `CODE_OF`        | contract, out (32 bytes)                     | 1 found, 0 no contract there         |
//! | 21 | `HASH`           | kind, ptr, len, out (32 bytes)               |                                      |
//! | 22 | `VERIFY`         | sig, sig_len, msg, msg_len, out (20 bytes)   | 1 valid (signer written), 0 not      |
//!
//! A coin in a value list is 24 bytes: asset id (u64) then amount (u128), both
//! big-endian. If an operation fails for a reason the contract can't recover
//! from (out of gas, a bad pointer, an oversize value), the VM stops the
//! contract on the spot; only `CALL` and `DEPLOY` report failure back.

pub const EXIT: u64 = 0;
pub const CALLER: u64 = 1;
pub const SLOT: u64 = 2;
pub const INPUT_LEN: u64 = 3;
pub const INPUT_READ: u64 = 4;
pub const OUTPUT_WRITE: u64 = 5;
pub const STORAGE_GET: u64 = 6;
pub const STORAGE_SET: u64 = 7;
pub const STORAGE_DELETE: u64 = 8;
pub const EMIT: u64 = 9;
pub const ME: u64 = 10;
pub const ORIGIN: u64 = 11;
pub const VALUE_COUNT: u64 = 12;
pub const VALUE_READ: u64 = 13;
pub const BALANCE: u64 = 14;
pub const TRANSFER: u64 = 15;
pub const CALL: u64 = 16;
pub const RETURN_LEN: u64 = 17;
pub const RETURN_READ: u64 = 18;
pub const DEPLOY: u64 = 19;
pub const CODE_OF: u64 = 20;
pub const HASH: u64 = 21;
pub const VERIFY: u64 = 22;

/// One past the highest call number.
pub const COUNT: u64 = 23;

/// What `STORAGE_GET` returns when the key has no value (-1).
pub const MISSING: u64 = u64::MAX;
/// What `STORAGE_GET` returns when the value is longer than `cap` (-2).
pub const TOO_BIG: u64 = u64::MAX - 1;

/// The stack every contract gets, at the top of its memory. Below it is one
/// unmapped page, so a stack overflow is a clean trap; the heap grows up from
/// the end of the program's data and stops at that page.
pub const STACK_SIZE: u64 = 256 * 1024;
/// The unmapped page between heap and stack.
pub const STACK_GUARD: u64 = 4096;

/// Bytes per coin in a value list.
pub const VALUE_ITEM_LEN: usize = 24;

/// `DEPLOY` takes more arguments than there are registers, so they travel in
/// memory: eight little-endian `u64`s, in this order.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DeployArgs {
    /// Pointer to the 32-byte code hash.
    pub code: u64,
    pub salt: u64,
    /// Pointer to and length of the init call data.
    pub init: u64,
    pub init_len: u64,
    pub gas: u64,
    /// Pointer to the value list and how many coins are in it.
    pub value: u64,
    pub value_count: u64,
    /// Where to write the new contract's 20-byte address.
    pub out: u64,
}

impl DeployArgs {
    /// Size in memory.
    pub const LEN: usize = 64;

    /// Read from the 64 bytes the contract passed.
    pub fn from_bytes(bytes: &[u8; Self::LEN]) -> Self {
        let w = |i: usize| u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
        DeployArgs {
            code: w(0),
            salt: w(1),
            init: w(2),
            init_len: w(3),
            gas: w(4),
            value: w(5),
            value_count: w(6),
            out: w(7),
        }
    }
}
