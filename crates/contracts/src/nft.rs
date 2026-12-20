//! `Nft`: a collection of one-of-a-kind tokens, like ERC-721.
//!
//! Each token has a number (from 1, in the order they were minted), one
//! owner, and a URI saying what it is (usually a link to JSON metadata, as on
//! Ethereum). Accounts with the `MINTER` role mint; whoever deploys the
//! collection is its admin and first minter.
//!
//! | Method                 | #  | Arguments                 | Result           |
//! |------------------------|----|---------------------------|------------------|
//! | `DEPLOY`               | 0  | admin, name, symbol       |                  |
//! | `TRANSFER`             | 1  | to, id                    |                  |
//! | `TRANSFER_FROM`        | 2  | from, to, id              |                  |
//! | `APPROVE`              | 3  | approved, id              |                  |
//! | `BURN`                 | 4  | id                        |                  |
//! | `MINT`                 | 5  | to, uri                   | id (u64)         |
//! | `SET_APPROVAL_FOR_ALL` | 6  | operator, approved (byte) |                  |
//! | `SET_MINTER`           | 7  | account, allowed (byte)   |                  |
//! | `TOTAL_SUPPLY`         | 8  |                           | amount           |
//! | `BALANCE_OF`           | 9  | account                   | amount           |
//! | `OWNER_OF`             | 10 | id                        | address          |
//! | `GET_APPROVED`         | 11 | id                        | address          |
//! | `NAME`                 | 12 |                           | bytes            |
//! | `SYMBOL`               | 13 |                           | bytes            |
//! | `IS_APPROVED_FOR_ALL`  | 14 | owner, operator           | byte             |
//! | `TOKEN_URI`            | 15 | id                        | bytes            |
//! | `MINTED`               | 16 |                           | u64              |
//!
//! Dev notes:
//! - **Same rules as ERC-721**: the owner, the token's approved account or
//!   one of the owner's operators may move it; moving clears the token's
//!   approval. `TRANSFER` is `TRANSFER_FROM` with the caller as `from`.
//! - **No "safe" transfers.** ERC-721's `safeTransferFrom` calls the
//!   receiver back so a contract cannot get stuck with a token. Here a
//!   contract that receives a token can always be called to send it on only
//!   if its code says so; check before sending to one.
//! - **URIs never change** once minted, so what someone bought stays what it
//!   was. They are 1..=`MAX_URI_LEN` bytes of UTF-8 with no control
//!   characters, shown as they are by explorers; whatever they point to is
//!   off the chain and can change.
//! - **Numbers are never reused**: a burned token's number stays burned.
//! - Name and symbol follow token rules (`Metadata::check`).

use crate::abi::{Reader, Writer};
use crate::access::{AccessControl, DEFAULT_ADMIN};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
#[allow(unused_imports)]
use crate::prelude::*;
use crate::token::Metadata;
use crate::types::{Address, Amount, Role};

/// May mint (shared with `Editions`).
pub const MINTER: Role = Role::new("MINTER");
/// Longest token URI, in bytes.
pub const MAX_URI_LEN: usize = 512;

const INIT: &[u8] = b"nft";
const NAME: &[u8] = b"nft/name";
const SYMBOL: &[u8] = b"nft/symbol";
const NEXT: &[u8] = b"nft/next";
const SUPPLY: &[u8] = b"nft/supply";
const OWNER: &[u8] = b"nft/owner";
const BALANCE: &[u8] = b"nft/balance";
const APPROVED: &[u8] = b"nft/approved";
const OPERATOR: &[u8] = b"nft/operator";
const URI: &[u8] = b"nft/uri";

/// The call-data method numbers (see the table above). Never renumber.
pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const TRANSFER: u8 = 1;
    pub const TRANSFER_FROM: u8 = 2;
    pub const APPROVE: u8 = 3;
    pub const BURN: u8 = 4;
    pub const MINT: u8 = 5;
    pub const SET_APPROVAL_FOR_ALL: u8 = 6;
    pub const SET_MINTER: u8 = 7;
    pub const TOTAL_SUPPLY: u8 = 8;
    pub const BALANCE_OF: u8 = 9;
    pub const OWNER_OF: u8 = 10;
    pub const GET_APPROVED: u8 = 11;
    pub const NAME: u8 = 12;
    pub const SYMBOL: u8 = 13;
    pub const IS_APPROVED_FOR_ALL: u8 = 14;
    pub const TOKEN_URI: u8 = 15;
    pub const MINTED: u8 = 16;
}

/// `BadInput` unless `uri` is 1..=`MAX_URI_LEN` bytes of UTF-8 with no
/// control characters (shared with `Editions`).
pub fn check_uri(uri: &[u8]) -> Result<()> {
    let ok = (1..=MAX_URI_LEN).contains(&uri.len())
        && core::str::from_utf8(uri).is_ok_and(|u| !u.chars().any(char::is_control));
    if ok {
        Ok(())
    } else {
        Err(Error::BadInput)
    }
}

/// Checks a collection's name and symbol and stores them under `name_key`
/// and `symbol_key` (shared with `Editions`).
pub(crate) fn set_names(
    ctx: &mut Context,
    keys: (&[u8], &[u8]),
    name: &[u8],
    symbol: &[u8],
) -> Result<()> {
    Metadata {
        name: name.to_vec(),
        symbol: symbol.to_vec(),
        decimals: 0,
    }
    .check()?;
    ctx.set(&[keys.0], name)?;
    ctx.set(&[keys.1], symbol)
}

pub(crate) fn number(ctx: &Context, parts: &[&[u8]]) -> Result<u64> {
    match ctx.get(parts)? {
        None => Ok(0),
        Some(bytes) => bytes
            .try_into()
            .map(u64::from_be_bytes)
            .map_err(|_| Error::CorruptStorage),
    }
}

pub(crate) fn flag(byte: u8) -> Result<bool> {
    match byte {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::BadInput),
    }
}

pub struct Nft;

impl Nft {
    /// The constructor: `admin` may grant and take back `MINTER`, and is the
    /// first minter.
    pub fn deploy(ctx: &mut Context, admin: Address, name: &[u8], symbol: &[u8]) -> Result<()> {
        ctx.init_once(INIT)?;
        if admin.is_zero() {
            return Err(Error::ZeroAddress);
        }
        set_names(ctx, (NAME, SYMBOL), name, symbol)?;
        AccessControl::grant_role_unchecked(ctx, DEFAULT_ADMIN, admin)?;
        AccessControl::grant_role_unchecked(ctx, MINTER, admin)
    }

    // ── Queries ─────────────────────────────────────────────────────────
    /// Who owns token `id`; `NoSuchToken` if it does not exist.
    pub fn owner_of(ctx: &Context, id: u64) -> Result<Address> {
        ctx.get_address(&[OWNER, &id.to_be_bytes()])?
            .ok_or(Error::NoSuchToken)
    }

    pub fn balance_of(ctx: &Context, account: Address) -> Result<Amount> {
        ctx.get_u128(&[BALANCE, &account.0])
    }

    /// How many tokens exist now (minted and not burned).
    pub fn total_supply(ctx: &Context) -> Result<Amount> {
        ctx.get_u128(&[SUPPLY])
    }

    /// How many were ever minted: the last number given out.
    pub fn minted(ctx: &Context) -> Result<u64> {
        number(ctx, &[NEXT])
    }

    pub fn get_approved(ctx: &Context, id: u64) -> Result<Address> {
        Self::owner_of(ctx, id)?;
        Ok(ctx
            .get_address(&[APPROVED, &id.to_be_bytes()])?
            .unwrap_or(Address::ZERO))
    }

    pub fn is_approved_for_all(ctx: &Context, owner: Address, operator: Address) -> Result<bool> {
        ctx.get_bool(&[OPERATOR, &owner.0, &operator.0])
    }

    pub fn token_uri(ctx: &Context, id: u64) -> Result<Vec<u8>> {
        Self::owner_of(ctx, id)?;
        ctx.get(&[URI, &id.to_be_bytes()])?
            .ok_or(Error::CorruptStorage)
    }

    pub fn name(ctx: &Context) -> Result<Vec<u8>> {
        ctx.get(&[NAME])?.ok_or(Error::CorruptStorage)
    }

    pub fn symbol(ctx: &Context) -> Result<Vec<u8>> {
        ctx.get(&[SYMBOL])?.ok_or(Error::CorruptStorage)
    }

    // ── Owners and operators ────────────────────────────────────────────
    /// Moves token `id` from `from` to `to`. The caller must be `from`, the
    /// token's approved account, or one of `from`'s operators.
    pub fn transfer_from(ctx: &mut Context, from: Address, to: Address, id: u64) -> Result<()> {
        let owner = Self::owner_of(ctx, id)?;
        if owner != from {
            return Err(Error::NotApproved);
        }
        Self::check_may_move(ctx, owner, id)?;
        if to.is_zero() {
            return Err(Error::ZeroAddress);
        }
        let key = id.to_be_bytes();
        ctx.delete(&[APPROVED, &key])?;
        if from != to {
            let had = Self::balance_of(ctx, from)?;
            ctx.set_u128(&[BALANCE, &from.0], had.saturating_sub(1))?;
            let has = Self::balance_of(ctx, to)?;
            ctx.set_u128(
                &[BALANCE, &to.0],
                has.checked_add(1).ok_or(Error::Overflow)?,
            )?;
            ctx.set_address(&[OWNER, &key], to)?;
        }
        ctx.emit(Event::NftTransfer { from, to, id })
    }

    /// Lets `approved` move token `id` once (zero clears it). The caller must
    /// own it or be one of the owner's operators.
    pub fn approve(ctx: &mut Context, approved: Address, id: u64) -> Result<()> {
        let owner = Self::owner_of(ctx, id)?;
        let caller = ctx.caller();
        if caller != owner && !Self::is_approved_for_all(ctx, owner, caller)? {
            return Err(Error::NotApproved);
        }
        let key = id.to_be_bytes();
        if approved.is_zero() {
            ctx.delete(&[APPROVED, &key])?;
        } else {
            ctx.set_address(&[APPROVED, &key], approved)?;
        }
        ctx.emit(Event::NftApproval {
            owner,
            approved,
            id,
        })
    }

    /// Lets `operator` move all of the caller's tokens here, or stops it.
    pub fn set_approval_for_all(
        ctx: &mut Context,
        operator: Address,
        approved: bool,
    ) -> Result<()> {
        let owner = ctx.caller();
        if operator.is_zero() || operator == owner {
            return Err(Error::BadInput);
        }
        ctx.set_bool(&[OPERATOR, &owner.0, &operator.0], approved)?;
        ctx.emit(Event::ApprovalForAll {
            owner,
            operator,
            approved,
        })
    }

    /// Destroys token `id`. The caller must be allowed to move it.
    pub fn burn(ctx: &mut Context, id: u64) -> Result<()> {
        let owner = Self::owner_of(ctx, id)?;
        Self::check_may_move(ctx, owner, id)?;
        let key = id.to_be_bytes();
        ctx.delete(&[OWNER, &key])?;
        ctx.delete(&[APPROVED, &key])?;
        ctx.delete(&[URI, &key])?;
        let had = Self::balance_of(ctx, owner)?;
        ctx.set_u128(&[BALANCE, &owner.0], had.saturating_sub(1))?;
        let supply = Self::total_supply(ctx)?;
        ctx.set_u128(&[SUPPLY], supply.saturating_sub(1))?;
        ctx.emit(Event::NftTransfer {
            from: owner,
            to: Address::ZERO,
            id,
        })
    }

    fn check_may_move(ctx: &Context, owner: Address, id: u64) -> Result<()> {
        let caller = ctx.caller();
        let allowed = caller == owner
            || ctx.get_address(&[APPROVED, &id.to_be_bytes()])? == Some(caller)
            || Self::is_approved_for_all(ctx, owner, caller)?;
        if allowed {
            Ok(())
        } else {
            Err(Error::NotApproved)
        }
    }

    // ── Minters and the admin ───────────────────────────────────────────
    /// Makes the next token, owned by `to`. Returns its number.
    pub fn mint(ctx: &mut Context, to: Address, uri: &[u8]) -> Result<u64> {
        AccessControl::check_role(ctx, MINTER)?;
        if to.is_zero() {
            return Err(Error::ZeroAddress);
        }
        check_uri(uri)?;
        let id = Self::minted(ctx)?.checked_add(1).ok_or(Error::Overflow)?;
        ctx.set(&[NEXT], &id.to_be_bytes())?;
        let key = id.to_be_bytes();
        ctx.set_address(&[OWNER, &key], to)?;
        ctx.set(&[URI, &key], uri)?;
        let has = Self::balance_of(ctx, to)?;
        ctx.set_u128(
            &[BALANCE, &to.0],
            has.checked_add(1).ok_or(Error::Overflow)?,
        )?;
        let supply = Self::total_supply(ctx)?;
        ctx.set_u128(&[SUPPLY], supply.checked_add(1).ok_or(Error::Overflow)?)?;
        ctx.emit(Event::NftTransfer {
            from: Address::ZERO,
            to,
            id,
        })?;
        Ok(id)
    }

    /// Gives or takes back `MINTER` (admin only).
    pub fn set_minter(ctx: &mut Context, account: Address, allowed: bool) -> Result<()> {
        if allowed {
            AccessControl::grant_role(ctx, MINTER, account)
        } else {
            AccessControl::revoke_role(ctx, MINTER, account)
        }
    }

    pub fn dispatch(ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
        let mut args = Reader::new(input);
        let nothing = Vec::new;
        Ok(match args.byte()? {
            method::DEPLOY => {
                let (admin, name, symbol) = (args.address()?, args.bytes()?, args.bytes()?);
                args.end()?;
                Self::deploy(ctx, admin, name, symbol)?;
                nothing()
            }
            method::TRANSFER => {
                let (to, id) = (args.address()?, args.number()?);
                args.end()?;
                let from = ctx.caller();
                Self::transfer_from(ctx, from, to, id)?;
                nothing()
            }
            method::TRANSFER_FROM => {
                let (from, to, id) = (args.address()?, args.address()?, args.number()?);
                args.end()?;
                Self::transfer_from(ctx, from, to, id)?;
                nothing()
            }
            method::APPROVE => {
                let (approved, id) = (args.address()?, args.number()?);
                args.end()?;
                Self::approve(ctx, approved, id)?;
                nothing()
            }
            method::BURN => {
                let id = args.number()?;
                args.end()?;
                Self::burn(ctx, id)?;
                nothing()
            }
            method::MINT => {
                let (to, uri) = (args.address()?, args.bytes()?);
                args.end()?;
                let id = Self::mint(ctx, to, uri)?;
                Writer::new().number(id).finish()
            }
            method::SET_APPROVAL_FOR_ALL => {
                let (operator, approved) = (args.address()?, flag(args.byte()?)?);
                args.end()?;
                Self::set_approval_for_all(ctx, operator, approved)?;
                nothing()
            }
            method::SET_MINTER => {
                let (account, allowed) = (args.address()?, flag(args.byte()?)?);
                args.end()?;
                Self::set_minter(ctx, account, allowed)?;
                nothing()
            }
            method::TOTAL_SUPPLY => {
                args.end()?;
                Writer::new().amount(Self::total_supply(ctx)?).finish()
            }
            method::BALANCE_OF => {
                let account = args.address()?;
                args.end()?;
                Writer::new()
                    .amount(Self::balance_of(ctx, account)?)
                    .finish()
            }
            method::OWNER_OF => {
                let id = args.number()?;
                args.end()?;
                Writer::new().address(Self::owner_of(ctx, id)?).finish()
            }
            method::GET_APPROVED => {
                let id = args.number()?;
                args.end()?;
                Writer::new().address(Self::get_approved(ctx, id)?).finish()
            }
            method::NAME => {
                args.end()?;
                Writer::new().bytes(&Self::name(ctx)?).finish()
            }
            method::SYMBOL => {
                args.end()?;
                Writer::new().bytes(&Self::symbol(ctx)?).finish()
            }
            method::IS_APPROVED_FOR_ALL => {
                let (owner, operator) = (args.address()?, args.address()?);
                args.end()?;
                let yes = Self::is_approved_for_all(ctx, owner, operator)?;
                Writer::new().byte(yes.into()).finish()
            }
            method::TOKEN_URI => {
                let id = args.number()?;
                args.end()?;
                Writer::new().bytes(&Self::token_uri(ctx, id)?).finish()
            }
            method::MINTED => {
                args.end()?;
                Writer::new().number(Self::minted(ctx)?).finish()
            }
            _ => return Err(Error::BadInput),
        })
    }
}
