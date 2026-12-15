//! Every limit the VM uses, in one place. Edit numbers here.
//!
//! Dev notes:
//! - These are consensus rules. Two nodes with different limits would
//!   disagree about whether a call succeeded, so change them like you would
//!   change gas prices: on purpose, for everyone at once.
//! - The limits exist so a hostile contract cannot make a node allocate or loop
//!   without bound. Gas stops loops; these stop big allocations.
//! - The sizes match the library: a storage value is at most
//!   `qwill_contracts::MAX_VALUE_LEN` bytes, and events are small.

use qwill_rv::Costs;

// ── Sizes ───────────────────────────────────────────────────────────────
/// Biggest contract accepted, in bytes of ELF.
pub const MAX_PROGRAM_LEN: usize = 256 * 1024;
/// A contract's whole address space: code, data, heap and stack.
pub const MAX_MEMORY_BYTES: usize = 4 * 1024 * 1024;
/// Longest call data, in bytes.
pub const MAX_INPUT_LEN: usize = 4096;

// ── Gas for starting a machine ──────────────────────────────────────────
/// Gas every run of a VM contract pays before it starts, for zeroing its
/// `MAX_MEMORY_BYTES` address space. Measured at about 180 µs, which is
/// what 25,000 gas of plain instructions takes (QW-08). Without it a
/// contract could call another thousands of times per transaction for
/// almost nothing.
pub const MACHINE_GAS: u64 = 25_000;
/// And per started KiB of the contract's ELF, for copying its segments in.
pub const MACHINE_GAS_PER_KIB: u64 = 10;
/// Longest return value, in bytes.
pub const MAX_OUTPUT_LEN: usize = 1024;
/// Longest storage key, in bytes. Keys are built from short labels and
/// addresses, so this is generous.
pub(crate) const MAX_KEY_LEN: usize = 512;
/// Longest encoded event, in bytes. The biggest real one is under 80.
pub(crate) const MAX_EVENT_LEN: usize = 1024;
/// Most bytes one `HASH` or `VERIFY` reads (a whole contract input's worth and more).
pub(crate) const MAX_HASH_INPUT: usize = 64 * 1024;
/// Most bytes of a signature in wire format (an ML-DSA-87 one is under 7 KB).
pub(crate) const MAX_SIGNATURE_LEN: usize = 8 * 1024;

// ── Gas per instruction ─────────────────────────────────────────────────
/// What each class of RISC-V instruction costs. Storage, hashing and calls
/// are priced by `qwill_contracts::gas` on top of the `ecall` itself.
pub const INSTRUCTION_COSTS: Costs = Costs {
    alu: 1,
    branch: 1,
    memory: 2,
    mul: 3,
    div: 8,
    ecall: 10,
};
