//! `qwill-chain`: the chain layer that ties the pieces together.
//!
//! ```text
//!   qwill-crypto    signatures (ML-DSA, ...)          \
//!   qwill-votes     forward-secure vote keys           \
//!   qwill-contracts smart contracts (native)            >  qwill-chain  ->  qwill (CLI)
//!   qwill-vm     smart contracts (RISC-V)           /
//! ```
//!
//! | You want to understand...        | Read                                   |
//! |----------------------------------|----------------------------------------|
//! | who an account is                | `address.rs`                           |
//! | how a validator changes its key  | `announce.rs`, then `votekeys.rs`      |
//! | how a block becomes final        | `chain.rs`                             |
//! | who holds a seat, and the bond   | `seats.rs`                             |
//! | how validators are paid          | `rewards.rs`                           |
//! | the whole thing running          | `devnet.rs`                            |
//! | the numbers you can tune         | `settings.rs`                          |
//!
//! # What is real and what is not yet
//!
//! Real: post-quantum signatures on transactions and announcements, one-time
//! vote keys checked against an on-chain registry, instant finality at two
//! thirds, one account one vote, bonded seats that change only at an epoch start
//! (a leaver's bond comes back after 3 days), contracts (native and RISC-V, deployable
//! by transaction) with gas, utility-based
//! rewards.
//!
//! Two networks (`network.rs`: a testnet with a faucet, and a mainnet that
//! starts with exactly 100,000,000 QWL), one native coin, and fees paid in it
//! and shared by the validators (`fees.rs`).
//!
//! Not built: networking between machines (so mainnet only runs as a
//! rehearsal on one machine), a fee market, vesting of the genesis allocations, leader
//! selection by randomness, persistence to disk, and contracts calling contracts. See the notes at the top of `chain.rs` and `rewards.rs`.
//! Nothing here has been audited.

mod address;
mod announce;
mod block;
mod chain;
mod codec;
mod contracts;
mod devnet;
mod error;
mod fees;
mod genesis;
mod hash;
pub mod journal;
mod ledger;
pub mod merkle;
mod network;
mod report;
mod rewards;
mod runtime;
mod seats;
mod settings;
mod slashing;
pub mod snapshot;
mod tx;
mod validator;
mod votekeys;
mod wallet;

pub use address::{
    address_of, address_of_wire, contract_address, native_code_hash, program_code_hash,
};
pub use announce::{build as build_announcement, verify as verify_announcement, Verified};
pub use block::{vote_message, Block, Vote};
pub use chain::{block_gas, tx_gas};
pub use chain::{verify_state_proof, Chain, StateProof, StorageProof};
pub use contracts::{
    collections_address, contract_message, editions_code_hash, media_address, nft_code_hash,
    sources_address, spaces_address, streams_address, token_code_hash, tokens_address, Deployed,
    NativeEntry, Registry, World, CONTRACT_MESSAGE_DOMAIN, EDITIONS_ABI, EDITIONS_CODE_NAME,
    NFT_ABI, NFT_CODE_NAME, TOKEN_ABI, TOKEN_CODE_NAME,
};
pub use devnet::{
    Config, Devnet, DEMO_GAS, FAUCET_AMOUNT, FAUCET_COOLDOWN_SLOTS, FAUCET_FEE_ALLOWANCE,
    FAUCET_NAME, FAUCET_TAPS, FLAKY_EVERY, MAX_KEY_HEIGHT, MAX_MEMPOOL, MAX_WALLETS,
    MIN_KEY_HEIGHT, NAMES, TESTNET_VALIDATOR_COINS,
};
pub use error::{Error, Result};
pub use fees::{cap as fee_cap, due as fee_due, fullness_ppm, next_base_fee, FEE_POOL};
pub use genesis::{Allocation, Genesis};
pub use hash::{shake, short, Hash};
pub use journal::Input;
pub use ledger::{Coin, Ledger};
pub use network::{ChainId, Network, Params};
pub use report::{
    Finalized, Released, Reward, SlotReport, SlotResult, TxKind, TxOutcome, TxReport,
};
pub use rewards::{split, Utility};
pub use runtime::{runtime_hash, Activation, Proposal, Runtime, Upgrades, GENESIS_RUNTIME};
pub use seats::{epoch_age, epoch_of, is_epoch_start, next_epoch_start, Seat, Seats};
pub use settings::*;
pub use slashing::Evidence;
pub use snapshot::SnapshotInfo;
pub use tx::{Body, FeeCaps, SignedTx, Tx};
pub use validator::{Action, Behavior, Validator, ROTATE_WHEN_LEFT};
pub use votekeys::{Accepted, VoteKeys};
pub use wallet::Wallet;
