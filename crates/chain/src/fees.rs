//! Fees: what a transaction pays, and who gets it.
//!
//! ```text
//! units = FEE_BASE / FEE_PER_GAS                 (100: being a transaction)
//!       + gas used                                (calls and deploys)
//!       + code bytes x FEE_PER_DEPLOY_BYTE / FEE_PER_GAS   (deploys)
//! price = min(max fee, base fee + tip)            per unit
//! fee   = units x price
//! ```
//!
//! **The fee market** (like Ethereum's EIP-1559). Every block has a base fee
//! per gas, kept by the chain (`Chain::base_fee`). After each final block it
//! moves by up to 1/8 toward demand: up if the block was more than half full
//! (by gas or by transaction count, whichever is fuller), down if less,
//! never below `BASE_FEE_FLOOR` (the old fixed price) nor above
//! `BASE_FEE_CEILING`. A transaction names the most it pays per gas and a
//! tip (`FeeCaps`, signed); it waits while the base fee is above its
//! maximum. A transaction signed without prices offers the floor and no tip
//! (`FeeCaps::LEGACY`), so old wallets work whenever the chain is quiet.
//!
//! **Where a fee goes:**
//! - units x floor: shared by the slot's validators by utility points, as
//!   before (paid with the slot, by the next block: `chain::Pending`);
//! - units x (base fee - floor): **burned**, so filling blocks to push the
//!   base fee up earns a proposer nothing;
//! - units x tip: to the block's proposer. Proposers put higher tips first.
//!
//! | Transaction | Units                              |
//! |-------------|------------------------------------|
//! | `Transfer`  | 100                                |
//! | `Call`      | 100 + gas used                     |
//! | `Deploy`    | 100 + gas used + the code's bytes  |
//! | `Leave`     | nothing (a seat must always be able to leave) |
//! | `Announce`  | nothing (a key rotation must never be priced out) |
//!
//! Dev notes:
//! - **The rules are the runtime's** (`runtime/`): it reserves, charges,
//!   refunds, burns and tips. The node keeps the base fee (consensus state)
//!   and hands each transaction its prices. The functions here mirror the
//!   genesis runtime for the node's own use (governance fees, quotes).
//! - **Reserve, then refund.** Before a transaction runs, the most it could
//!   cost (all its gas at its max fee) moves to `FEE_POOL`; what it did not
//!   use comes back. A sender that cannot cover that is refused BEFORE it
//!   uses its transaction number.
//! - **`FEE_POOL` is an address nobody can sign for.**
//! - Governance transactions (runtime proposals and approvals) are priced
//!   by the node at the floor, never by the runtime (QW-03).

use crate::settings::{
    BASE_FEE_CEILING, BASE_FEE_CHANGE_DENOMINATOR, BASE_FEE_FLOOR, BLOCK_TARGET_PPM, FEE_BASE,
    FEE_PER_DEPLOY_BYTE, FEE_PER_GAS, MAX_TX_GAS,
};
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

/// The next block's base fee, after a block at `base_fee` that was
/// `fullness_ppm` full (parts per million). Moves by at most
/// 1/`BASE_FEE_CHANGE_DENOMINATOR`, toward `BLOCK_TARGET_PPM`, and stays
/// between the floor and the ceiling.
pub fn next_base_fee(base_fee: u128, fullness_ppm: u64) -> u128 {
    let target = u128::from(BLOCK_TARGET_PPM);
    let full = u128::from(fullness_ppm.min(1_000_000));
    let next = if full >= target {
        let delta = base_fee * (full - target) / target / BASE_FEE_CHANGE_DENOMINATOR;
        // Always move up at least one unit when over target, so a low base
        // fee is not stuck by rounding.
        base_fee + delta.max(u128::from(full > target))
    } else {
        base_fee - base_fee * (target - full) / target / BASE_FEE_CHANGE_DENOMINATOR
    };
    next.clamp(BASE_FEE_FLOOR, BASE_FEE_CEILING)
}

/// How full a block was: its gas against the block's limit, or its
/// transactions against the most a block holds, whichever is fuller.
pub fn fullness_ppm(gas_used: u64, txs: usize) -> u64 {
    let by_gas = u128::from(gas_used) * 1_000_000 / u128::from(crate::settings::BLOCK_GAS_LIMIT);
    let by_count = txs as u128 * 1_000_000 / crate::settings::MAX_TXS_PER_BLOCK as u128;
    by_gas.max(by_count).min(1_000_000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_fee_follows_demand_within_its_bounds() {
        // Half full: no change. Full: up 1/8. Empty: down 1/8.
        let fee = 8_000;
        assert_eq!(next_base_fee(fee, 500_000), fee);
        assert_eq!(next_base_fee(fee, 1_000_000), 9_000);
        assert_eq!(next_base_fee(fee, 0), 7_000);
        // Never below the floor, never above the ceiling.
        assert_eq!(next_base_fee(BASE_FEE_FLOOR, 0), BASE_FEE_FLOOR);
        assert_eq!(next_base_fee(BASE_FEE_CEILING, 1_000_000), BASE_FEE_CEILING);
        // At the floor a full block still moves it (by at least one unit).
        assert!(next_base_fee(BASE_FEE_FLOOR, 1_000_000) > BASE_FEE_FLOOR);
        // Full blocks in a row raise it fast; empty ones bring it back.
        let mut fee = BASE_FEE_FLOOR;
        for _ in 0..60 {
            fee = next_base_fee(fee, 1_000_000);
        }
        assert!(fee > 100 * BASE_FEE_FLOOR, "{fee}");
        for _ in 0..200 {
            fee = next_base_fee(fee, 0);
        }
        assert_eq!(fee, BASE_FEE_FLOOR);
    }

    #[test]
    fn fullness_is_the_fuller_of_gas_and_count() {
        assert_eq!(fullness_ppm(0, 0), 0);
        assert_eq!(
            fullness_ppm(crate::settings::BLOCK_GAS_LIMIT / 2, 0),
            500_000
        );
        assert_eq!(
            fullness_ppm(0, crate::settings::MAX_TXS_PER_BLOCK),
            1_000_000
        );
        assert_eq!(fullness_ppm(u64::MAX, 0), 1_000_000);
    }
}
