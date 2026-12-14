//! Fees: what a transaction pays, and who gets it.
//!
//! ```text
//! fee = FEE_BASE                          (every fee-paying transaction)
//!     + FEE_PER_GAS x gas used            (calls and deploys)
//!     + FEE_PER_DEPLOY_BYTE x code bytes  (deploys)
//! ```
//!
//! Paid in the native coin, in its smallest unit (a millionth). With the
//! shipped numbers a plain transfer costs 0.001 QWL, and 10,000 gas costs 0.1 QWL.
//!
//! | Transaction | Pays                                   |
//! |-------------|----------------------------------------|
//! | `Transfer`  | the base fee                           |
//! | `Call`      | base + gas actually used               |
//! | `Deploy`    | base + gas used + the code's bytes     |
//! | `Leave`     | nothing (a seat must always be able to leave) |
//! | `Announce`  | nothing (a key rotation must never be priced out) |
//!
//! Dev notes:
//! - **Reserve, then refund.** Before a transaction runs, the most it could
//!   cost (`cap`: gas LIMIT, not gas used) is moved from the sender into
//!   `FEE_POOL`. After it runs, what it did not use goes back. So a sender can
//!   never run something it cannot pay for, and a failed call still pays for
//!   the gas it burned, like on Ethereum. A transaction whose sender cannot
//!   cover `cap` is refused BEFORE it uses its transaction number, so the
//!   sender can fund the account and send it again.
//! - **The pool is shared, never burned.** At the end of the slot everything
//!   in `FEE_POOL` is split among that slot's validators by the same utility
//!   points as the reward (`rewards::split`), dust to the proposer. So
//!   `FEE_SHARED_PERCENT` is 100 and the pool is empty between blocks.
//! - **`FEE_POOL` is an address nobody can sign for.** An address is the hash
//!   of a public key, so there is no key for this one; coins sent there on
//!   purpose just become part of the next slot's share.
//! - **No fee market.** The price is fixed. When blocks are routinely full
//!   (`MAX_TXS_PER_BLOCK`), the next step is a price that moves with demand
//!   (a base fee that rises and falls) and a tip for the proposer; that is not
//!   built. Until then a full block is just first come, first served.
//! - **Fees do not remove the points-farming weakness** (a proposer can still
//!   include its own transactions to earn the +2 points each), they make it
//!   cost something: every such transaction pays the base fee, and only
//!   the proposer's own share of it comes back.

use crate::settings::{FEE_BASE, FEE_PER_DEPLOY_BYTE, FEE_PER_GAS, MAX_TX_GAS};
use crate::tx::Body;
use qwill_contracts::Address;

/// Where a slot's fees wait to be shared. Nobody holds a key for it.
pub const FEE_POOL: Address = Address([0xFE; 20]);

/// The most `body` can cost: what the sender must hold, and what is reserved.
pub fn cap(body: &Body) -> u128 {
    match body {
        Body::Leave => 0,
        Body::Transfer { .. } => FEE_BASE,
        Body::Call { gas_limit, .. } | Body::CallWith { gas_limit, .. } => {
            FEE_BASE + gas(clamp(*gas_limit))
        }
        Body::Deploy {
            gas_limit,
            code: program,
            ..
        } => FEE_BASE + gas(clamp(*gas_limit)) + code(program.len()),
        Body::ProposeRuntime { code: program } => FEE_BASE + code(program.len()),
        Body::ApproveRuntime { .. } => FEE_BASE,
    }
}

/// What `body` pays once it has run and used `gas_used` gas. Never more than
/// `cap`.
pub fn due(body: &Body, gas_used: u64) -> u128 {
    let most = cap(body);
    let fee = match body {
        Body::Leave => 0,
        Body::Transfer { .. } => FEE_BASE,
        Body::Call { .. } | Body::CallWith { .. } => FEE_BASE + gas(gas_used),
        Body::Deploy { code: program, .. } => FEE_BASE + gas(gas_used) + code(program.len()),
        Body::ProposeRuntime { code: program } => FEE_BASE + code(program.len()),
        Body::ApproveRuntime { .. } => FEE_BASE,
    };
    fee.min(most)
}

/// The gas limit the chain will honour, as in `Chain::apply_signed`.
fn clamp(gas_limit: u64) -> u64 {
    gas_limit.min(MAX_TX_GAS)
}

fn gas(units: u64) -> u128 {
    u128::from(units) * FEE_PER_GAS
}

fn code(bytes: usize) -> u128 {
    bytes as u128 * FEE_PER_DEPLOY_BYTE
}
