//! `qwill-sdk`: the one crate a contract needs.
//!
//! ```ignore
//! use qwill_sdk::*;
//!
//! pub struct Tips;
//!
//! #[contract(events("Tipped(address from, amount value)"))]
//! impl Tips {
//!     #[call(payable)]
//!     fn tip(ctx: &mut Context<'_>) -> Result<()> {
//!         let value = ctx.value(Asset::NATIVE);
//!         let from = ctx.caller();
//!         Self::emit_tipped(ctx, from, value)
//!     }
//!
//!     #[view]
//!     fn total(ctx: &Context<'_>) -> Result<Amount> {
//!         let me = ctx.me();
//!         ctx.balance(me, Asset::NATIVE)
//!     }
//! }
//! ```
//!
//! That generates `Tips::dispatch` (the entry point), `Tips::ABI` (the JSON
//! manifest that explorers, wallets and `qwill contract` read), `Tips::TIPPED`
//! (the event's topic) and `Tips::emit_tipped`. Built for the VM
//! (`riscv64im-unknown-none-elf`), it also defines the `call` entry point and
//! puts the manifest in the `.qwill_abi` ELF section.
//!
//! The crate is `no_std`: contracts run without an operating system. The
//! everyday `alloc` names (`Vec`, `String`, `vec!`, `format!`, ...) come with
//! `use qwill_sdk::*`, so contract code reads like ordinary Rust.

#![no_std]

extern crate alloc;

pub use alloc::borrow::ToOwned;
pub use alloc::boxed::Box;
pub use alloc::string::{String, ToString};
pub use alloc::vec::Vec;
pub use alloc::{format, vec};
pub use qwill_contract_macros::contract;
pub use qwill_contracts::*;
