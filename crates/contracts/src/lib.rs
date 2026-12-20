//! # Contracts: smart contracts for Qwill
//!
//! A *contract* is a small program that lives on the chain, owns some storage,
//! and runs when someone calls it. This crate is two things:
//!
//! 1. **The engine** (`State`, `Context`, gas): runs a contract safely.
//! 2. **The library** (`Ownable`, `AccessControl`, `Pausable`, `Token`): tested
//!    building blocks, modeled on OpenZeppelin Contracts, so nobody writes
//!    their own access control at 2 a.m.
//!
//! Start with `managed_token.rs`. It is about 100 lines and uses everything.
//!
//! ## If you know OpenZeppelin
//!
//! | OpenZeppelin                  | Here                                         |
//! |-------------------------------|----------------------------------------------|
//! | `Ownable`                     | [`Ownable`]                                  |
//! | `AccessControl`               | [`AccessControl`] (admin manages all roles)  |
//! | `Pausable`                    | [`Pausable`]                                 |
//! | `ERC20`, `ERC20Burnable`      | [`Token`]                                    |
//! | Contracts Wizard output       | [`ManagedToken`]                             |
//! | `Initializable`               | `ctx.init_once(label)`                       |
//! | `msg.sender`                  | `ctx.caller()`                               |
//! | `SafeMath`                    | not needed: `checked_add` / `checked_sub`    |
//! | `ReentrancyGuard`             | not needed: contracts cannot call each other yet |
//! | `Address.isContract`, proxies | not built yet (see the end of this page)     |
//!
//! ## The rules this library follows
//!
//! 1. **No inheritance.** A contract is a struct of functions. Each function
//!    lists its checks and its work, top to bottom. No hooks, no overrides.
//! 2. **Guards go first.** `Pausable::when_not_paused(ctx)?;` and
//!    `AccessControl::check_role(ctx, MINTER)?;` are the first lines of a
//!    function, the way a Solidity modifier would be.
//! 3. **`_unchecked` means "no permission check".** Anything with that suffix
//!    does the work but does not ask who is calling. Wrap it in your own
//!    guarded function; never expose it directly. Everything without the
//!    suffix checks its own permissions.
//! 4. **Errors, not reverts.** Return `Err(...)`; the engine throws away
//!    every write and event from that call. There is no half-done state.
//! 5. **Zero is never stored.** Missing means 0 / false, and writing 0 /
//!    false deletes the key. Empty wallets cost nothing.
//! 6. **Each module owns a storage label** (`ownable/...`, `roles/...`,
//!    `pausable/...`, `token/...`). Two modules in one contract can never collide
//!    as long as you pick a new label for your own state.
//! 7. **Read-only means `&Context`.** If a function only reads, give it a
//!    `&Context` and the compiler guarantees it cannot write.
//!
//! ## Write your first contract
//!
//! ```
//! use qwill_contracts::{Address, Context, Ownable, Result, State};
//!
//! /// A counter that only its owner can bump.
//! struct Counter;
//!
//! impl Counter {
//!     const COUNT: &'static [u8] = b"counter/count"; // your own storage label
//!
//!     fn deploy(ctx: &mut Context, owner: Address) -> Result<()> {
//!         Ownable::init(ctx, owner)
//!     }
//!
//!     fn count(ctx: &Context) -> Result<u128> {
//!         ctx.get_u128(&[Self::COUNT])
//!     }
//!
//!     fn bump(ctx: &mut Context) -> Result<()> {
//!         Ownable::only_owner(ctx)?; // guard first
//!         let next = Self::count(ctx)? + 1;
//!         ctx.set_u128(&[Self::COUNT], next)
//!     }
//! }
//!
//! let owner = Address::from_byte(1);
//! let stranger = Address::from_byte(2);
//! let mut state = State::default();
//! const GAS: u64 = 100_000;
//!
//! // Deploy = the first call, running `deploy`.
//! state.call(owner, 0, GAS, |ctx| Counter::deploy(ctx, owner)).result.unwrap();
//!
//! // The owner can bump; a stranger cannot, and a failed call changes nothing.
//! state.call(owner, 1, GAS, Counter::bump).result.unwrap();
//! assert!(state.call(stranger, 2, GAS, Counter::bump).result.is_err());
//! assert_eq!(state.view(Counter::count).unwrap(), 1);
//! ```
//!
//! ## What is NOT built yet (so you know where the edges are)
//!
//! - **Deploying code from outside is in the `qwill-vm` crate, not here.**
//!   In this crate a contract is Rust compiled into the node, like a Substrate
//!   pallet. `qwill-vm` runs the same contract compiled to RISC-V: this crate
//!   builds for `riscv64im-unknown-none-elf` too, and `Context` then calls out to the VM host
//!   (see `guest.rs`). Contract code is unchanged.
//! - **Contracts calling contracts.** That is also what would make reentrancy
//!   possible, so `ReentrancyGuard` arrives with it, not before.
//! - **A contract registry.** One `State` is one contract's storage. A chain needs a
//!   map from contract address to `State`.
//! - **Real addresses and fees.** `Address` is a plain byte array here. The
//!   chain derives it from a hash of the post-quantum public key, and turns
//!   gas into a fee.
//! - **Upgrades and governance** (`UUPS`, `Governor`, timelocks).
//! - **Audit.** Nothing here has been reviewed by anyone but its author. Treat
//!   it as a design and a test suite, not as production security.

// On the real guest target there is no standard library, only `core` and
// `alloc`. Calling `core` "std" lets the shared code keep its `std::fmt`-style
// paths; `prelude` brings back `Vec`, `String`, `vec!` and friends.
#![cfg_attr(all(guest, target_os = "none"), no_std)]

extern crate alloc;
#[cfg(all(guest, target_os = "none"))]
extern crate core as std;

/// What the standard prelude would give, for modules built in both worlds.
#[allow(unused_imports)]
mod prelude {
    pub(crate) use alloc::borrow::ToOwned;
    pub(crate) use alloc::boxed::Box;
    pub(crate) use alloc::format;
    pub(crate) use alloc::string::{String, ToString};
    pub(crate) use alloc::vec;
    pub(crate) use alloc::vec::Vec;
}

/// For code generated by `#[contract]`: names that work with or without std.
#[doc(hidden)]
pub mod __private {
    pub use alloc::string::String;
    pub use alloc::vec::Vec;
}

pub mod syscall;

mod abi;
mod access;
#[cfg(not(guest))] // built into the node; never compiled for the VM
mod collections;
mod context_typed;
mod editions;
mod error;
mod event;
pub mod gas;
mod key;
mod managed_token;
#[cfg(not(guest))] // built into the node; never compiled for the VM
mod media;
mod nft;
mod pausable;
#[cfg(not(guest))] // built into the node; never compiled for the VM
mod sources;
#[cfg(not(guest))] // built into the node; never compiled for the VM
mod spaces;
#[cfg(not(guest))] // built into the node; never compiled for the VM
mod streams;
mod token;
#[cfg(not(guest))] // built into the node; never compiled for the VM
mod tokens;
mod types;

// Two builds of the same crate. Native: run a contract directly against a
// `State`. Guest: run inside the RISC-V VM, where `Context` calls out to the
// host with `ecall`. Contract code is the same in both. See `build.rs`.
#[cfg_attr(guest, path = "guest.rs")]
mod context;
#[cfg(not(guest))]
mod state;
#[cfg(not(guest))]
mod world;

pub use abi::{Reader, Writer};
pub use access::{AccessControl, Ownable, DEFAULT_ADMIN};
#[cfg(not(guest))]
pub use collections::{
    method as collections_method, Collections, MadeCollection, KIND_EDITIONS, KIND_NFT,
};
pub use context::Context;
#[cfg(guest)]
pub use context::{run, sys, Asset, CodeHash, HashKind};
pub use editions::{method as editions_method, Editions, MAX_BATCH as MAX_EDITIONS_BATCH};
pub use error::{Error, Result};
pub use event::{Event, MAX_EVENTS_PER_TX, MAX_LOG_DATA, MAX_TOPICS};
pub use key::key;
pub use managed_token::{method, ManagedToken, DECIMALS, MINTER, NAME, PAUSER, SYMBOL};
#[cfg(not(guest))]
pub use media::{
    check_cid as check_media_cid, file_gas as media_file_gas, method as media_method, Media,
    MediaInfo, CID_LEN as MEDIA_CID_LEN, CID_PREFIX as MEDIA_CID_PREFIX,
    GAS_PER_KIB as MEDIA_GAS_PER_KIB, IPFS_BLOCK, MAX_FILE_BYTES as MAX_MEDIA_FILE_BYTES,
};
pub use nft::{
    check_uri as check_nft_uri, method as nft_method, Nft, MAX_URI_LEN as MAX_NFT_URI_LEN,
    MINTER as NFT_MINTER,
};
pub use pausable::Pausable;
#[cfg(not(guest))]
pub use sources::{
    decode_bundle, encode_bundle, method as sources_method, SourceInfo, Sources,
    MAX_BUNDLE as MAX_SOURCE_BUNDLE, MAX_FILES as MAX_SOURCE_FILES, MAX_PATH as MAX_SOURCE_PATH,
};
#[cfg(not(guest))]
pub use spaces::{
    file as space_file, method as space_method, SpaceInfo, Spaces, CHUNK as SPACE_CHUNK,
    MAX_KEY_LEN as MAX_SPACE_KEY_LEN, MAX_NAME_LEN as MAX_SPACE_NAME_LEN, MAX_SPACE_BYTES,
};
#[cfg(not(guest))]
pub use state::State;
#[cfg(not(guest))]
pub use streams::{
    method as stream_method, Post, Profile, Streams, MAX_BIO, MAX_DISPLAY, MAX_LINK, MAX_MEDIA,
    MAX_NAME_LEN as MAX_ACCOUNT_NAME_LEN, MAX_POST, MIN_NAME_LEN as MIN_ACCOUNT_NAME_LEN,
};
pub use token::{
    Metadata as TokenMetadata, Token, MAX_DECIMALS as MAX_TOKEN_DECIMALS,
    MAX_NAME_LEN as MAX_TOKEN_NAME_LEN, MAX_SYMBOL_LEN as MAX_TOKEN_SYMBOL_LEN,
};
#[cfg(not(guest))]
pub use tokens::{method as tokens_method, Made as MadeToken, Tokens};
pub use types::{Address, Amount, Role, ADDRESS_LEN, MAX_ROLE_LEN, MAX_VALUE_LEN};
#[cfg(not(guest))]
pub use world::{
    create, execute, Asset, Backend, Call, Changes, Checkpoint, CodeHash, Create, Frame, FrameKind,
    HashKind, Journal, Outcome, Value, MAX_CALL_DEPTH, MAX_VALUE_ITEMS, REENTRY_LABEL,
};
