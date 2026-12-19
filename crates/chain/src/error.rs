//! Everything that can go wrong at the chain layer.
//!
//! Dev notes:
//! - Errors here are about the CHAIN (bad signature, wrong slot, no quorum).
//!   Errors inside a contract are `qwill_contracts::Error`, carried in
//!   `InitFailed` or in a call's `Outcome`.
//! - Variants carry the numbers involved, so a log line explains itself.

use qwill_contracts::Address;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum Error {
    // ── Keys and signatures ─────────────────────────────────────────────
    #[error("signature problem: {0}")]
    Crypto(#[from] qwill_crypto::Error),
    #[error("vote key problem: {0}")]
    VoteKey(String),
    #[error("{0} is not quantum-safe; accounts must use a post-quantum scheme")]
    WeakScheme(&'static str),
    #[error("malformed {0}")]
    Malformed(&'static str),
    #[error("the waiting list is full ({0} transactions); try again in a few slots")]
    MempoolFull(usize),
    #[error("the faucet is empty; the testnet has handed out everything it was given")]
    FaucetDry,
    #[error("this address already used the faucet; it can again at slot {ready_at}")]
    FaucetCooldown { ready_at: u64 },
    #[error("the mainnet has no faucet; coins come from the genesis allocation and rewards")]
    FaucetOff,
    #[error("bad genesis: {0}")]
    BadGenesis(String),
    #[error("a new seat must start voting by slot {latest}, not {first_slot}")]
    JoinTooLate { first_slot: u64, latest: u64 },
    #[error("runtime failed: {0}")]
    Runtime(String),
    #[error("runtime upgrade refused: {0}")]
    UpgradeRefused(String),
    #[error("name `{0}` is not usable: 1 to 16 letters, digits, - or _, and not taken")]
    BadName(String),

    // ── Vote-key rotation ───────────────────────────────────────────────
    #[error("announcement number {got} is not the next one (expected {expected})")]
    BadSequence { expected: u32, got: u32 },
    #[error("a new key must go live at slot {earliest} or later, not slot {got}")]
    TooSoon { earliest: u64, got: u64 },
    #[error("that vote key already belongs to {0}; each account needs a key of its own")]
    VoteKeyTaken(Address),
    #[error("{0} has no vote key")]
    NoVoteKey(Address),
    #[error("{who} has no vote key for slot {slot}")]
    NoKeyForSlot { who: Address, slot: u64 },
    #[error("bad vote: {0}")]
    BadVote(String),
    #[error("the base fee is {base_fee} per gas and this transaction pays at most {max_fee}: sign it with a higher max fee, or send it when the base fee has come down")]
    FeeTooLow { base_fee: u128, max_fee: u128 },
    #[error("bad votes for the parent block: {0}")]
    BadLastCommit(&'static str),
    #[error("bad snapshot: {0}")]
    BadSnapshot(String),
    #[error("bad evidence: {0}")]
    BadEvidence(&'static str),
    #[error("{0} was slashed already")]
    AlreadySlashed(Address),

    // ── Seats ───────────────────────────────────────────────────────────
    #[error("a new seat must start at the start of an epoch (a multiple of {epoch} slots), not slot {got}")]
    NotEpochStart { epoch: u64, got: u64 },
    #[error("the validator set is full ({0} seats)")]
    SetFull(usize),

    #[error("the block names a state root this chain does not have")]
    WrongStateRoot,
    #[error("block time {got} ms must be after its parent's ({parent} ms)")]
    TimeNotAfterParent { got: u64, parent: u64 },
    #[error(
        "block time {got} ms is more than {drift} ms ahead of this validator's clock ({now} ms)"
    )]
    TimeInFuture { got: u64, now: u64, drift: u64 },
    #[error("this seat starts voting at slot {joins_at}; its key can change after that")]
    SeatNotLiveYet { joins_at: u64 },
    #[error("{limit} new seats already join at slot {first_slot}; apply for a later epoch")]
    EpochFull { first_slot: u64, limit: usize },
    #[error("{0} already holds a seat")]
    AlreadySeated(Address),
    #[error("{0} holds no seat")]
    NoSeat(Address),
    #[error("{0} is already leaving")]
    AlreadyLeaving(Address),
    #[error("the validator set needs at least {0} seats, so none can leave yet")]
    TooFewSeats(usize),

    // ── Contracts ──────────────────────────────────────────────────────────
    #[error("no contract at {0}")]
    UnknownContract(Address),
    #[error("a contract is already deployed at {0}")]
    AlreadyDeployed(Address),
    #[error("contract refused: {0}")]
    BadProgram(String),
    #[error("the contract's setup call failed: {error}")]
    InitFailed {
        error: qwill_contracts::Error,
        gas_used: u64,
    },

    // ── Accounts ────────────────────────────────────────────────────────
    #[error("insufficient funds: have {have}, need {need}")]
    InsufficientFunds { have: u128, need: u128 },
    #[error("cannot cover the fee: the most this transaction can cost is {need} (smallest units) and the account has {have}")]
    CannotPayFee { have: u128, need: u128 },
    #[error("amount too large")]
    Overflow,
    #[error("wrong transaction number: expected {expected}, got {got}")]
    BadNonce { expected: u64, got: u64 },

    // ── Blocks ──────────────────────────────────────────────────────────
    #[error("block is for slot {got}, but the chain is at slot {expected}")]
    WrongSlot { expected: u64, got: u64 },
    #[error("block does not build on the chain's head")]
    WrongParent,
    #[error("the block is too big: {0}")]
    BlockTooBig(&'static str),
    #[error("slot {slot} belongs to {expected}, not {got}")]
    WrongProposer {
        slot: u64,
        expected: Address,
        got: Address,
    },
    #[error("only {have} valid votes, {need} needed to finalize")]
    NoQuorum { have: usize, need: usize },
}
