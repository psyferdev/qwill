//! `Token`: a fungible token with balances and allowances.
//!
//! Counterpart of OpenZeppelin's `ERC20` (plus `ERC20Burnable`).
//!
//! `Token` is the bare ledger. It has no owner, no minter and no pause switch;
//! you add those around it (see `managed_token.rs` for the pattern).
//!
//! Storage:
//!
//! | Key                                    | Value                        |
//! |----------------------------------------|------------------------------|
//! | `token/supply`                         | total tokens in existence    |
//! | `token/balance`, account               | that account's balance       |
//! | `token/allowance`, owner, spender      | how much spender may move    |
//!
//! Dev notes:
//! - **No name, symbol or decimals in storage.** They never change, so keep
//!   them as `const`s in your own contract. That is less state to store, sync
//!   and pay for.
//! - **`_unchecked` means "no permission check", not "no safety".** Balances,
//!   overflow and zero-address rules are always enforced. What is skipped is
//!   *who may call*: `mint_unchecked` will happily mint for anyone, so your
//!   contract must guard it (usually with a role).
//! - **Infinite approval.** An allowance of `u128::MAX` is treated as
//!   unlimited and is not reduced when spent, like OpenZeppelin does. It saves
//!   a write on every transfer.
//! - **Zero amounts** are allowed everywhere and just emit an event.
//! - The known `approve` race (changing an allowance from 5 to 3 lets a
//!   spender grab 5 then 3) is not fixed here. The usual advice stands:
//!   set an allowance to 0 first, or approve exactly once per purpose.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::{Address, Amount};

const SUPPLY: &[u8] = b"token/supply";
const BALANCE: &[u8] = b"token/balance";
const ALLOWANCE: &[u8] = b"token/allowance";

pub struct Token;

impl Token {
    // ── Queries ─────────────────────────────────────────────────────────
    pub fn total_supply(ctx: &Context) -> Result<Amount> {
        ctx.get_u128(&[SUPPLY])
    }

    pub fn balance_of(ctx: &Context, account: Address) -> Result<Amount> {
        ctx.get_u128(&[BALANCE, &account.0])
    }

    pub fn allowance(ctx: &Context, owner: Address, spender: Address) -> Result<Amount> {
        ctx.get_u128(&[ALLOWANCE, &owner.0, &spender.0])
    }

    // ── Calls anyone can make (on their own tokens) ─────────────────────
    /// Sends `amount` from the caller to `to`.
    pub fn transfer(ctx: &mut Context, to: Address, amount: Amount) -> Result<()> {
        let from = ctx.caller();
        Self::transfer_unchecked(ctx, from, to, amount)
    }

    /// Lets `spender` move up to `amount` of the caller's tokens.
    pub fn approve(ctx: &mut Context, spender: Address, amount: Amount) -> Result<()> {
        if spender.is_zero() {
            return Err(Error::ZeroAddress);
        }
        let owner = ctx.caller();
        ctx.set_u128(&[ALLOWANCE, &owner.0, &spender.0], amount)?;
        ctx.emit(Event::Approval {
            owner,
            spender,
            amount,
        })
    }

    /// Moves `amount` from `from` to `to`, spending the caller's allowance.
    pub fn transfer_from(
        ctx: &mut Context,
        from: Address,
        to: Address,
        amount: Amount,
    ) -> Result<()> {
        let spender = ctx.caller();
        Self::spend_allowance(ctx, from, spender, amount)?;
        Self::transfer_unchecked(ctx, from, to, amount)
    }

    /// Destroys `amount` of the caller's own tokens.
    pub fn burn(ctx: &mut Context, amount: Amount) -> Result<()> {
        let from = ctx.caller();
        Self::burn_unchecked(ctx, from, amount)
    }

    // ── Unchecked: for your own guarded wrappers ────────────────────────
    /// Creates `amount` new tokens for `to`. NO permission check: wrap it.
    pub fn mint_unchecked(ctx: &mut Context, to: Address, amount: Amount) -> Result<()> {
        if to.is_zero() {
            return Err(Error::ZeroAddress);
        }
        let supply = Self::total_supply(ctx)?
            .checked_add(amount)
            .ok_or(Error::Overflow)?;
        ctx.set_u128(&[SUPPLY], supply)?;

        let balance = Self::balance_of(ctx, to)?
            .checked_add(amount)
            .ok_or(Error::Overflow)?;
        ctx.set_u128(&[BALANCE, &to.0], balance)?;

        ctx.emit(Event::Transfer {
            from: Address::ZERO,
            to,
            amount,
        })
    }

    /// Destroys `amount` of `from`'s tokens. NO permission check: wrap it.
    pub fn burn_unchecked(ctx: &mut Context, from: Address, amount: Amount) -> Result<()> {
        if from.is_zero() {
            return Err(Error::ZeroAddress);
        }
        let have = Self::balance_of(ctx, from)?;
        let remaining = have
            .checked_sub(amount)
            .ok_or(Error::InsufficientBalance { have, need: amount })?;
        ctx.set_u128(&[BALANCE, &from.0], remaining)?;

        // Supply is the sum of all balances, so it can never be below one.
        let supply = Self::total_supply(ctx)?
            .checked_sub(amount)
            .ok_or(Error::CorruptStorage)?;
        ctx.set_u128(&[SUPPLY], supply)?;

        ctx.emit(Event::Transfer {
            from,
            to: Address::ZERO,
            amount,
        })
    }

    /// Moves tokens between any two accounts. NO permission check: wrap it.
    pub fn transfer_unchecked(
        ctx: &mut Context,
        from: Address,
        to: Address,
        amount: Amount,
    ) -> Result<()> {
        if from.is_zero() || to.is_zero() {
            return Err(Error::ZeroAddress);
        }
        let have = Self::balance_of(ctx, from)?;
        let remaining = have
            .checked_sub(amount)
            .ok_or(Error::InsufficientBalance { have, need: amount })?;
        ctx.set_u128(&[BALANCE, &from.0], remaining)?;

        // Read the receiver AFTER writing the sender. If `from == to`, this
        // sees the reduced balance and the two writes cancel out correctly.
        let received = Self::balance_of(ctx, to)?
            .checked_add(amount)
            .ok_or(Error::Overflow)?;
        ctx.set_u128(&[BALANCE, &to.0], received)?;

        ctx.emit(Event::Transfer { from, to, amount })
    }

    // ── Internal ────────────────────────────────────────────────────────
    fn spend_allowance(
        ctx: &mut Context,
        owner: Address,
        spender: Address,
        amount: Amount,
    ) -> Result<()> {
        let have = Self::allowance(ctx, owner, spender)?;
        if have == Amount::MAX {
            return Ok(()); // unlimited: nothing to reduce
        }
        let remaining = have
            .checked_sub(amount)
            .ok_or(Error::InsufficientAllowance { have, need: amount })?;
        ctx.set_u128(&[ALLOWANCE, &owner.0, &spender.0], remaining)
    }
}
