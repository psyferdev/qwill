//! Everything that can go wrong in a contract.
//!
//! Dev notes:
//! - There is no `revert` and no `require`. A contract returns `Err(...)` and
//!   `State::call` throws away every write the call made. Use `?` freely.
//! - Variants carry the numbers or addresses involved, so a failed call
//!   explains itself without a debugger.
//! - Add your own contract's errors here, one variant each, in the section at the
//!   bottom, and give each a new `code()` number.
//! - **Codes are an ABI.** A VM contract reports failure as a one-byte code
//!   (see `code()`), and tools translate it back. Never renumber a code; only
//!   add new ones at the end. Code 0 means success and is never used here.

#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::{Address, Amount, Role};
use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    // ── The engine ──────────────────────────────────────────────────────
    /// The call used more gas than it was given.
    OutOfGas,
    /// A value in storage has the wrong shape. Only a bug can cause this.
    CorruptStorage,
    /// `init_once` was called a second time for the same label.
    AlreadyInitialized,

    // ── Shared ──────────────────────────────────────────────────────────
    /// An address was zero where a real one is required.
    ZeroAddress,
    /// A number would have gone past `u128::MAX`.
    Overflow,

    // ── Access ──────────────────────────────────────────────────────────
    NotOwner {
        caller: Address,
    },
    MissingRole {
        account: Address,
        role: Role,
    },
    /// You may only give up your own roles.
    CanOnlyRenounceForSelf,

    // ── Pausable ────────────────────────────────────────────────────────
    Paused,
    NotPaused,

    // ── Token ───────────────────────────────────────────────────────────
    InsufficientBalance {
        have: Amount,
        need: Amount,
    },
    InsufficientAllowance {
        have: Amount,
        need: Amount,
    },

    // ── Calls and the VM ────────────────────────────────────────────────
    /// Call data could not be understood: unknown method, or the wrong
    /// number of bytes for its arguments.
    BadInput,
    /// A value was longer than `MAX_VALUE_LEN`.
    ValueTooLarge,
    /// The VM guest crashed: a panic, a bad memory access, or a call
    /// the host refused.
    Trap,
    /// The VM guest reported failure with this code (see `code()`). The
    /// details (like which balance was short) are not carried across.
    Reverted {
        code: u8,
    },

    // ── Spaces ──────────────────────────────────────────────────────────
    /// There is no space with that number.
    NoSuchSpace,
    /// A space's files add up to more than `MAX_SPACE_BYTES`, or one is empty
    /// that must not be.
    SpaceTooLarge,

    // ── Streams ─────────────────────────────────────────────────────────
    /// Someone already has that name.
    NameTaken,
    /// This account already has a name, and names are for good.
    AlreadyNamed,
    /// There is no post with that number.
    NoSuchPost,

    // ── Media ───────────────────────────────────────────────────────────
    /// That file is already on the chain: use the CID that is there.
    MediaExists,

    // ── Contracts calling contracts (see `world.rs`) ──────────────────────────
    /// There is no contract at that address.
    NoSuchContract,
    /// That contract is already running further up this call, and has not
    /// said it may be called again (`allow_reentry`).
    Reentrant,
    /// Calls went more than `MAX_CALL_DEPTH` deep.
    CallTooDeep,
    /// A read-only call (`view_call`) tried to write, emit or move coins.
    ReadOnly,
    /// No coin or asset with that id.
    UnknownAsset,
    /// No code with that hash is on the chain to make a copy of.
    NoSuchCode,
    /// A contract already lives at the address a deploy would use.
    ContractExists,
    /// This chain cannot do that here (hashing or signature checks outside a
    /// chain, for example in a bare `State` test).
    Unsupported,
    /// Coins were sent to a method that does not take them.
    NotPayable,
    /// The transaction already kept `MAX_EVENTS_PER_TX` events.
    TooManyEvents,

    // ── Collections (`nft.rs`, `editions.rs`) ───────────────────────────
    /// No token with that number exists (never minted, or burned).
    NoSuchToken,
    /// The caller neither owns the token nor was approved to move it.
    NotApproved,
}

impl Error {
    /// The one-byte code a VM contract uses to report this error. Never 0.
    pub const fn code(&self) -> u8 {
        match self {
            Self::OutOfGas => 1,
            Self::CorruptStorage => 2,
            Self::AlreadyInitialized => 3,
            Self::ZeroAddress => 4,
            Self::Overflow => 5,
            Self::NotOwner { .. } => 6,
            Self::MissingRole { .. } => 7,
            Self::CanOnlyRenounceForSelf => 8,
            Self::Paused => 9,
            Self::NotPaused => 10,
            Self::InsufficientBalance { .. } => 11,
            Self::InsufficientAllowance { .. } => 12,
            Self::BadInput => 13,
            Self::ValueTooLarge => 14,
            Self::Trap => 15,
            Self::Reverted { .. } => 16,
            Self::NoSuchSpace => 17,
            Self::SpaceTooLarge => 18,
            Self::NameTaken => 19,
            Self::AlreadyNamed => 20,
            Self::NoSuchPost => 21,
            Self::MediaExists => 22,
            Self::NoSuchContract => 23,
            Self::Reentrant => 24,
            Self::CallTooDeep => 25,
            Self::ReadOnly => 26,
            Self::UnknownAsset => 27,
            Self::NoSuchCode => 28,
            Self::ContractExists => 29,
            Self::Unsupported => 30,
            Self::NotPayable => 31,
            Self::TooManyEvents => 32,
            Self::NoSuchToken => 33,
            Self::NotApproved => 34,
        }
    }

    /// A readable name for a code, for logs and `Display`.
    pub const fn code_name(code: u8) -> &'static str {
        match code {
            1 => "out of gas",
            2 => "corrupt storage",
            3 => "already initialized",
            4 => "zero address",
            5 => "overflow",
            6 => "not owner",
            7 => "missing role",
            8 => "can only renounce for self",
            9 => "paused",
            10 => "not paused",
            11 => "insufficient balance",
            12 => "insufficient allowance",
            13 => "bad input",
            14 => "value too large",
            15 => "trap",
            16 => "reverted",
            17 => "no such space",
            18 => "space too large",
            19 => "name taken",
            20 => "already named",
            21 => "no such post",
            22 => "media exists",
            23 => "no such contract",
            24 => "reentrant call",
            25 => "calls too deep",
            26 => "read-only call",
            27 => "unknown asset",
            28 => "no such code",
            29 => "contract exists",
            30 => "unsupported",
            31 => "not payable",
            32 => "too many events",
            33 => "no such token",
            34 => "not the owner or approved",
            _ => "unknown error",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotOwner { caller } => write!(f, "{caller} is not the owner"),
            Self::MissingRole { account, role } => {
                write!(f, "{account} does not have role {role}")
            }
            Self::InsufficientBalance { have, need } => {
                write!(f, "insufficient balance: have {have}, need {need}")
            }
            Self::InsufficientAllowance { have, need } => {
                write!(f, "insufficient allowance: have {have}, need {need}")
            }
            Self::Reverted { code } => {
                write!(f, "reverted: {} (code {code})", Self::code_name(*code))
            }
            other => f.write_str(Self::code_name(other.code())),
        }
    }
}

impl std::error::Error for Error {}
