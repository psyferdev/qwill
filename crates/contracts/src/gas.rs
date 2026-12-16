//! What each operation costs. Tune the numbers here; nothing else changes.
//!
//! Dev notes:
//! - Gas exists so a contract that loops forever, or writes too much, stops. It
//!   is the only defense, because contracts are just code.
//! - Reads are cheap, writes cost per byte. On a chain built for the smallest
//!   possible state, the per-byte write price IS the storage fee.
//! - These are placeholders until we benchmark real nodes. What matters now
//!   is the shape: reads < events < writes, and writes grow with size.

#[allow(unused_imports)]
use crate::prelude::*;
/// Reading one storage value.
pub const READ: u64 = 10;

/// Starting price of a write...
pub const WRITE: u64 = 100;
/// ...plus this much for every byte of key and value.
pub const WRITE_PER_BYTE: u64 = 2;

/// Deleting a value. Cheaper than writing: it frees space.
pub const DELETE: u64 = 50;

/// Emitting one event.
pub const EVENT: u64 = 40;

/// Gas given to `State::view` calls (read-only queries).
pub const VIEW_LIMIT: u64 = 1_000_000;

// ── Calls, value and the world outside a contract (see `world.rs`) ─────────
/// Calling another contract, before the gas it is given.
pub const CALL: u64 = 700;
/// Each coin attached to a call or sent with `transfer`.
pub const VALUE: u64 = 300;
/// Moving coins out of a contract (`transfer`).
pub const TRANSFER: u64 = 500;
/// Looking up a balance, or what code a contract runs.
pub const BALANCE: u64 = 40;
/// Deploying a copy of code already on the chain, before its setup call.
pub const DEPLOY: u64 = 20_000;
/// Hashing: a start price...
pub const HASH: u64 = 30;
/// ...plus this much per 32 bytes hashed.
pub const HASH_PER_WORD: u64 = 6;
/// Copying bytes the host already holds into a contract (a VM contract
/// reading what its last call returned): this much per 32 bytes (QW-14).
pub const COPY_PER_WORD: u64 = 3;
/// Checking one post-quantum signature (ML-DSA, FN-DSA). It is real work.
/// SLH-DSA, several times slower, costs `VERIFY_SLOW` instead.
pub const VERIFY: u64 = 50_000;
/// Checking one SLH-DSA signature: measured at about 4x an ML-DSA check
/// (QW-25).
pub const VERIFY_SLOW: u64 = 200_000;
