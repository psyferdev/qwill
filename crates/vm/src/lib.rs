//! `qwill-vm`: runs contracts compiled to RISC-V (RV64IM), inside the same
//! state engine that runs native contracts.
//!
//! ```ignore
//! let vm = Vm::new();
//! let program = vm.load(&elf_bytes)?;            // checked once
//! let mut state = State::default();
//! let outcome = program.call(&mut state, caller, slot, gas_limit, &call_data);
//! ```
//!
//! `outcome` is the same `Outcome` a native call gives: the result bytes (or
//! the error), the events, and the gas used. A failed call changes nothing.
//!
//! # The interface (the whole contract between a contract and the VM)
//!
//! A contract is a statically linked RV64IM ELF executable, built for
//! `riscv64im-unknown-none-elf`. The VM:
//!
//! 1. maps its segments into a fresh `MAX_MEMORY_BYTES` address space
//!    (code read-only and executable, data never executable),
//! 2. points `sp` at the top of that memory and jumps to the entry point,
//! 3. answers its `ecall`s: the call number in `a7`, arguments in `a0..a6`,
//!    the result in `a0`. The table is `qwill_contracts::syscall`.
//!
//! The call ends when the contract makes the `EXIT` ecall: code 0 is success,
//! 1 to 255 is that error (see `Error::code`). The contract runtime in
//! `qwill-contracts` (`guest.rs`) does all of this for you: write the contract
//! with the library or the `#[contract]` macro and you never see an ecall.
//!
//! # Gas
//!
//! One pool. Every instruction costs gas (`settings::INSTRUCTION_COSTS`: 1 for
//! arithmetic, more for memory, multiply and divide), every storage operation
//! costs what `qwill_contracts::gas` says, and both come out of the same
//! `gas_limit`. See `host.rs` for how they are kept in step.
//!
//! # Dev notes
//!
//! - **Source of truth.** The ecall table lives in
//!   `crates/contracts/src/syscall.rs`, shared by this crate (the host) and the
//!   guest library. Add a call there, handle it in `host.rs`, wrap it in
//!   `guest.rs`. Never renumber.
//! - **Writing a contract for the VM.** See `guests/tip-jar` (with the
//!   `#[contract]` macro) or `guests/managed-token` (by hand): a library crate
//!   plus `.cargo/config.toml` and `rust-toolchain.toml` that make
//!   `cargo build --release` produce the ELF. `qwill contract build` does it
//!   for you.
//! - **Contracts calling contracts.** A `CALL` runs the callee (native or
//!   another VM machine) right there, inside the ecall, against the same
//!   transaction journal. Gas is synced before and after, so the callee's gas
//!   comes out of the caller's.
//! - **The interpreter** is `qwill-rv`: no dependencies, no `unsafe`, checked
//!   against the official riscv-tests. See
//!   `docs/decisions/0001-execution-and-proofs.md` for why RISC-V.

mod abi;
mod host;
mod program;
mod settings;

pub use abi::{abi_of, section, ABI_SECTION, MAX_ABI_LEN};
pub use program::{LoadError, Program, Vm};
pub use settings::{
    INSTRUCTION_COSTS, MACHINE_GAS, MACHINE_GAS_PER_KIB, MAX_INPUT_LEN, MAX_MEMORY_BYTES,
    MAX_OUTPUT_LEN, MAX_PROGRAM_LEN,
};
