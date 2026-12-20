//! `Editions`: a collection of tokens that come in many copies, like
//! ERC-1155.
//!
//! A minter `CREATE`s an edition (it gets the next number, from 1, and a
//! URI), then `MINT`s copies of it to anyone. Copies of one edition are
//! interchangeable; an edition with one copy is a one-of-a-kind token.
//! Whoever deploys the collection is its admin and first minter.
//!
//! | Method                 | #  | Arguments                       | Result          |
//! |------------------------|----|---------------------------------|-----------------|
//! | `DEPLOY`               | 0  | admin, name, symbol             |                 |
//! | `TRANSFER_FROM`        | 1  | from, to, id, amount            |                 |
//! | `BATCH_TRANSFER_FROM`  | 2  | from, to, n, n x (id, amount)   |                 |
//! | `CREATE`               | 3  | uri                             | id (u64)        |
//! | `BURN`                 | 4  | from, id, amount                |                 |
//! | `MINT`                 | 5  | to, id, amount                  |                 |
//! | `SET_APPROVAL_FOR_ALL` | 6  | operator, approved (byte)       |                 |
//! | `SET_MINTER`           | 7  | account, allowed (byte)         |                 |
//! | `TOTAL_SUPPLY`         | 8  | id                              | amount          |
//! | `BALANCE_OF`           | 9  | account, id                     | amount          |
//! | `BALANCE_OF_BATCH`     | 10 | n, n x (account, id)            | n amounts       |
//! | `EDITIONS`             | 11 |                                 | u64             |
//! | `NAME`                 | 12 |                                 | bytes           |
//! | `SYMBOL`               | 13 |                                 | bytes           |
//! | `IS_APPROVED_FOR_ALL`  | 14 | owner, operator                 | byte            |
//! | `URI`                  | 15 | id                              | bytes           |
//!
//! Dev notes:
//! - **Same rules as ERC-1155**: `from` itself or one of its operators may
//!   move or burn its copies; there is no per-edition allowance. A batch is
//!   all or nothing and emits one `EditionTransfer` per item.
//! - **No receiver callbacks** (ERC-1155's `onERC1155Received`), as in
//!   `Nft`: check that a contract can send copies on before sending to it.
//! - **URIs never change** (`check_uri`). Editions are numbered here rather
//!   than chosen by the minter, so an edition always exists before it has
//!   copies, and its URI is set exactly once.
//! - A batch holds at most `MAX_BATCH` items.

use crate::abi::{Reader, Writer};
use crate::access::{AccessControl, DEFAULT_ADMIN};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
use crate::nft::{check_uri, flag, number, set_names, MINTER};
#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::{Address, Amount};

/// Most items in one batch call.
pub const MAX_BATCH: u64 = 64;

const INIT: &[u8] = b"editions";
const NAME: &[u8] = b"ed/name";
const SYMBOL: &[u8] = b"ed/symbol";
const NEXT: &[u8] = b"ed/next";
const SUPPLY: &[u8] = b"ed/supply";
const BALANCE: &[u8] = b"ed/balance";
const OPERATOR: &[u8] = b"ed/operator";
const URI: &[u8] = b"ed/uri";

/// The call-data method numbers (see the table above). Never renumber.
pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const TRANSFER_FROM: u8 = 1;
    pub const BATCH_TRANSFER_FROM: u8 = 2;
    pub const CREATE: u8 = 3;
    pub const BURN: u8 = 4;
    pub const MINT: u8 = 5;
    pub const SET_APPROVAL_FOR_ALL: u8 = 6;
    pub const SET_MINTER: u8 = 7;
    pub const TOTAL_SUPPLY: u8 = 8;
    pub const BALANCE_OF: u8 = 9;
    pub const BALANCE_OF_BATCH: u8 = 10;
    pub const EDITIONS: u8 = 11;
    pub const NAME: u8 = 12;
    pub const SYMBOL: u8 = 13;
    pub const IS_APPROVED_FOR_ALL: u8 = 14;
    pub const URI: u8 = 15;
}

pub struct Editions;

impl Editions {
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
    /// How many editions were created: the last number given out.
    pub fn editions(ctx: &Context) -> Result<u64> {
        number(ctx, &[NEXT])
    }

    fn check_exists(ctx: &Context, id: u64) -> Result<()> {
        if id == 0 || id > Self::editions(ctx)? {
            Err(Error::NoSuchToken)
        } else {
            Ok(())
        }
    }

    pub fn balance_of(ctx: &Context, account: Address, id: u64) -> Result<Amount> {
        ctx.get_u128(&[BALANCE, &id.to_be_bytes(), &account.0])
    }

    /// Copies of edition `id` that exist now.
    pub fn total_supply(ctx: &Context, id: u64) -> Result<Amount> {
        ctx.get_u128(&[SUPPLY, &id.to_be_bytes()])
    }

    pub fn uri(ctx: &Context, id: u64) -> Result<Vec<u8>> {
        Self::check_exists(ctx, id)?;
        ctx.get(&[URI, &id.to_be_bytes()])?
            .ok_or(Error::CorruptStorage)
    }

    pub fn is_approved_for_all(ctx: &Context, owner: Address, operator: Address) -> Result<bool> {
        ctx.get_bool(&[OPERATOR, &owner.0, &operator.0])
    }

    // ── Owners and operators ────────────────────────────────────────────
    /// Moves `amount` copies of edition `id` from `from` to `to`.
    pub fn transfer_from(
        ctx: &mut Context,
        from: Address,
        to: Address,
        id: u64,
        amount: Amount,
    ) -> Result<()> {
        Self::check_may_move(ctx, from)?;
        Self::move_copies(ctx, from, to, id, amount)
    }

    /// `transfer_from` for several editions at once: all or nothing.
    pub fn batch_transfer_from(
        ctx: &mut Context,
        from: Address,
        to: Address,
        items: &[(u64, Amount)],
    ) -> Result<()> {
        if items.len() as u64 > MAX_BATCH {
            return Err(Error::BadInput);
        }
        Self::check_may_move(ctx, from)?;
        for &(id, amount) in items {
            Self::move_copies(ctx, from, to, id, amount)?;
        }
        Ok(())
    }

    /// Destroys `amount` of `from`'s copies of edition `id`.
    pub fn burn(ctx: &mut Context, from: Address, id: u64, amount: Amount) -> Result<()> {
        Self::check_may_move(ctx, from)?;
        Self::check_exists(ctx, id)?;
        Self::take(ctx, from, id, amount)?;
        let supply = Self::total_supply(ctx, id)?;
        ctx.set_u128(&[SUPPLY, &id.to_be_bytes()], supply.saturating_sub(amount))?;
        let operator = ctx.caller();
        ctx.emit(Event::EditionTransfer {
            operator,
            from,
            to: Address::ZERO,
            id,
            amount,
        })
    }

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

    fn check_may_move(ctx: &Context, from: Address) -> Result<()> {
        let caller = ctx.caller();
        if caller == from || Self::is_approved_for_all(ctx, from, caller)? {
            Ok(())
        } else {
            Err(Error::NotApproved)
        }
    }

    fn move_copies(
        ctx: &mut Context,
        from: Address,
        to: Address,
        id: u64,
        amount: Amount,
    ) -> Result<()> {
        Self::check_exists(ctx, id)?;
        if to.is_zero() {
            return Err(Error::ZeroAddress);
        }
        if from != to {
            Self::take(ctx, from, id, amount)?;
            Self::give(ctx, to, id, amount)?;
        } else if Self::balance_of(ctx, from, id)? < amount {
            return Err(Error::InsufficientBalance {
                have: Self::balance_of(ctx, from, id)?,
                need: amount,
            });
        }
        let operator = ctx.caller();
        ctx.emit(Event::EditionTransfer {
            operator,
            from,
            to,
            id,
            amount,
        })
    }

    fn take(ctx: &mut Context, from: Address, id: u64, amount: Amount) -> Result<()> {
        let have = Self::balance_of(ctx, from, id)?;
        let left = have
            .checked_sub(amount)
            .ok_or(Error::InsufficientBalance { have, need: amount })?;
        ctx.set_u128(&[BALANCE, &id.to_be_bytes(), &from.0], left)
    }

    fn give(ctx: &mut Context, to: Address, id: u64, amount: Amount) -> Result<()> {
        let have = Self::balance_of(ctx, to, id)?;
        let now = have.checked_add(amount).ok_or(Error::Overflow)?;
        ctx.set_u128(&[BALANCE, &id.to_be_bytes(), &to.0], now)
    }

    // ── Minters and the admin ───────────────────────────────────────────
    /// A new edition with `uri` and no copies yet. Returns its number.
    pub fn create(ctx: &mut Context, uri: &[u8]) -> Result<u64> {
        AccessControl::check_role(ctx, MINTER)?;
        check_uri(uri)?;
        let id = Self::editions(ctx)?.checked_add(1).ok_or(Error::Overflow)?;
        ctx.set(&[NEXT], &id.to_be_bytes())?;
        ctx.set(&[URI, &id.to_be_bytes()], uri)?;
        ctx.emit(Event::UriSet { id })?;
        Ok(id)
    }

    /// Makes `amount` new copies of edition `id` for `to`.
    pub fn mint(ctx: &mut Context, to: Address, id: u64, amount: Amount) -> Result<()> {
        AccessControl::check_role(ctx, MINTER)?;
        Self::check_exists(ctx, id)?;
        if to.is_zero() {
            return Err(Error::ZeroAddress);
        }
        let supply = Self::total_supply(ctx, id)?;
        let supply = supply.checked_add(amount).ok_or(Error::Overflow)?;
        ctx.set_u128(&[SUPPLY, &id.to_be_bytes()], supply)?;
        Self::give(ctx, to, id, amount)?;
        let operator = ctx.caller();
        ctx.emit(Event::EditionTransfer {
            operator,
            from: Address::ZERO,
            to,
            id,
            amount,
        })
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
        let count = |args: &mut Reader| -> Result<u64> {
            let n = args.number()?;
            if n > MAX_BATCH {
                return Err(Error::BadInput);
            }
            Ok(n)
        };
        Ok(match args.byte()? {
            method::DEPLOY => {
                let (admin, name, symbol) = (args.address()?, args.bytes()?, args.bytes()?);
                args.end()?;
                Self::deploy(ctx, admin, name, symbol)?;
                nothing()
            }
            method::TRANSFER_FROM => {
                let (from, to) = (args.address()?, args.address()?);
                let (id, amount) = (args.number()?, args.amount()?);
                args.end()?;
                Self::transfer_from(ctx, from, to, id, amount)?;
                nothing()
            }
            method::BATCH_TRANSFER_FROM => {
                let (from, to) = (args.address()?, args.address()?);
                let n = count(&mut args)?;
                let mut items = Vec::new();
                for _ in 0..n {
                    items.push((args.number()?, args.amount()?));
                }
                args.end()?;
                Self::batch_transfer_from(ctx, from, to, &items)?;
                nothing()
            }
            method::CREATE => {
                let uri = args.bytes()?;
                args.end()?;
                let id = Self::create(ctx, uri)?;
                Writer::new().number(id).finish()
            }
            method::BURN => {
                let (from, id, amount) = (args.address()?, args.number()?, args.amount()?);
                args.end()?;
                Self::burn(ctx, from, id, amount)?;
                nothing()
            }
            method::MINT => {
                let (to, id, amount) = (args.address()?, args.number()?, args.amount()?);
                args.end()?;
                Self::mint(ctx, to, id, amount)?;
                nothing()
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
                let id = args.number()?;
                args.end()?;
                Writer::new().amount(Self::total_supply(ctx, id)?).finish()
            }
            method::BALANCE_OF => {
                let (account, id) = (args.address()?, args.number()?);
                args.end()?;
                Writer::new()
                    .amount(Self::balance_of(ctx, account, id)?)
                    .finish()
            }
            method::BALANCE_OF_BATCH => {
                let n = count(&mut args)?;
                let mut asks = Vec::new();
                for _ in 0..n {
                    asks.push((args.address()?, args.number()?));
                }
                args.end()?;
                let mut out = Writer::new();
                for (account, id) in asks {
                    out = out.amount(Self::balance_of(ctx, account, id)?);
                }
                out.finish()
            }
            method::EDITIONS => {
                args.end()?;
                Writer::new().number(Self::editions(ctx)?).finish()
            }
            method::NAME => {
                args.end()?;
                Writer::new()
                    .bytes(&ctx.get(&[NAME])?.ok_or(Error::CorruptStorage)?)
                    .finish()
            }
            method::SYMBOL => {
                args.end()?;
                Writer::new()
                    .bytes(&ctx.get(&[SYMBOL])?.ok_or(Error::CorruptStorage)?)
                    .finish()
            }
            method::IS_APPROVED_FOR_ALL => {
                let (owner, operator) = (args.address()?, args.address()?);
                args.end()?;
                let yes = Self::is_approved_for_all(ctx, owner, operator)?;
                Writer::new().byte(yes.into()).finish()
            }
            method::URI => {
                let id = args.number()?;
                args.end()?;
                Writer::new().bytes(&Self::uri(ctx, id)?).finish()
            }
            _ => return Err(Error::BadInput),
        })
    }
}
