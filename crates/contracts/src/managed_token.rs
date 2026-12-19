//! `ManagedToken`: a complete contract built from the library. Read this one
//! first; it shows the whole pattern.
//!
//! Counterpart of what the OpenZeppelin Contracts Wizard generates for
//! "ERC20, Mintable, Burnable, Pausable, Roles".
//!
//! | Job            | Provided by                                   |
//! |----------------|-----------------------------------------------|
//! | the ledger     | [`Token`]                                     |
//! | who may mint   | [`AccessControl`], role `MINTER`              |
//! | who may pause  | [`AccessControl`], role `PAUSER`              |
//! | emergency stop | [`Pausable`]                                  |
//!
//! Dev notes: how composition works here
//! - There is **no inheritance and no hooks**. A contract is a struct of plain
//!   functions. Each public function lists, top to bottom, exactly the checks
//!   that run: guard first, then the work. What you read is what executes.
//! - To change a rule, edit one line. To pause something, add
//!   `Pausable::when_not_paused(ctx)?;` above it. To restrict something, add
//!   a `check_role` line.
//! - `approve` is NOT paused, `transfer`, `transfer_from`, `mint` and `burn`
//!   are. That matches OpenZeppelin (it pauses balance changes, not
//!   permissions). Change it by adding or removing one line.
//! - Name, symbol and decimals are constants, not storage (see `token.rs`).

use crate::abi::{Reader, Writer};
use crate::access::{AccessControl, DEFAULT_ADMIN};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::pausable::Pausable;
#[allow(unused_imports)]
use crate::prelude::*;
use crate::token::{Metadata, Token};
use crate::types::{Address, Amount, Role};

// ── Settings ────────────────────────────────────────────────────────────
pub const NAME: &str = "Managed Token";
pub const SYMBOL: &str = "MTK";
pub const DECIMALS: u8 = 9;

pub const MINTER: Role = Role::new("MINTER");
pub const PAUSER: Role = Role::new("PAUSER");

const INIT: &[u8] = b"managed_token";

/// The call-data layout, for wallets and for the VM. The first byte of
/// call data is one of these; the arguments follow, in the order listed, as
/// described in `abi.rs`. Never renumber a method, only add new ones.
///
/// | Method           | # | Arguments                      | Result            |
/// |------------------|---|--------------------------------|-------------------|
/// | `DEPLOY`         | 0 | admin, supply                  |                   |
/// | `TRANSFER`       | 1 | to, amount                     |                   |
/// | `TRANSFER_FROM`  | 2 | from, to, amount               |                   |
/// | `APPROVE`        | 3 | spender, amount                |                   |
/// | `BURN`           | 4 | amount                         |                   |
/// | `MINT`           | 5 | to, amount                     |                   |
/// | `PAUSE`          | 6 |                                |                   |
/// | `UNPAUSE`        | 7 |                                |                   |
/// | `TOTAL_SUPPLY`   | 8 |                                | amount            |
/// | `BALANCE_OF`     | 9 | account                        | amount            |
/// | `ALLOWANCE`      | 10| owner, spender                 | amount            |
/// | `PAUSED`         | 11|                                | one byte, 0 or 1  |
pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const TRANSFER: u8 = 1;
    pub const TRANSFER_FROM: u8 = 2;
    pub const APPROVE: u8 = 3;
    pub const BURN: u8 = 4;
    pub const MINT: u8 = 5;
    pub const PAUSE: u8 = 6;
    pub const UNPAUSE: u8 = 7;
    pub const TOTAL_SUPPLY: u8 = 8;
    pub const BALANCE_OF: u8 = 9;
    pub const ALLOWANCE: u8 = 10;
    pub const PAUSED: u8 = 11;
    pub const NAME: u8 = 12;
    pub const SYMBOL: u8 = 13;
    pub const DECIMALS: u8 = 14;
    /// Setup with the token's own name, symbol and decimals (what the
    /// `Tokens` factory uses); `DEPLOY` keeps the constants above.
    pub const DEPLOY_WITH_METADATA: u8 = 15;
}

pub struct ManagedToken;

impl ManagedToken {
    /// The constructor. Run it once, as the deploying call. `admin` gets every
    /// role and the whole initial supply.
    pub fn deploy(ctx: &mut Context, admin: Address, initial_supply: Amount) -> Result<()> {
        ctx.init_once(INIT)?;
        if admin.is_zero() {
            return Err(Error::ZeroAddress);
        }
        AccessControl::grant_role_unchecked(ctx, DEFAULT_ADMIN, admin)?;
        AccessControl::grant_role_unchecked(ctx, MINTER, admin)?;
        AccessControl::grant_role_unchecked(ctx, PAUSER, admin)?;
        if initial_supply > 0 {
            Token::mint_unchecked(ctx, admin, initial_supply)?;
        }
        Ok(())
    }

    // ── Everyone ────────────────────────────────────────────────────────
    /// `deploy`, with the token's own name, symbol and decimals in storage.
    pub fn deploy_with_metadata(
        ctx: &mut Context,
        admin: Address,
        initial_supply: Amount,
        metadata: &Metadata,
    ) -> Result<()> {
        Token::set_metadata_unchecked(ctx, metadata)?;
        Self::deploy(ctx, admin, initial_supply)
    }

    /// The stored metadata, or this contract's constants.
    pub fn metadata(ctx: &Context) -> Result<Metadata> {
        Ok(Token::metadata(ctx)?.unwrap_or_else(|| Metadata {
            name: NAME.as_bytes().to_vec(),
            symbol: SYMBOL.as_bytes().to_vec(),
            decimals: DECIMALS,
        }))
    }

    pub fn transfer(ctx: &mut Context, to: Address, amount: Amount) -> Result<()> {
        Pausable::when_not_paused(ctx)?;
        Token::transfer(ctx, to, amount)
    }

    pub fn transfer_from(
        ctx: &mut Context,
        from: Address,
        to: Address,
        amount: Amount,
    ) -> Result<()> {
        Pausable::when_not_paused(ctx)?;
        Token::transfer_from(ctx, from, to, amount)
    }

    pub fn approve(ctx: &mut Context, spender: Address, amount: Amount) -> Result<()> {
        Token::approve(ctx, spender, amount)
    }

    pub fn burn(ctx: &mut Context, amount: Amount) -> Result<()> {
        Pausable::when_not_paused(ctx)?;
        Token::burn(ctx, amount)
    }

    // ── Role holders ────────────────────────────────────────────────────
    pub fn mint(ctx: &mut Context, to: Address, amount: Amount) -> Result<()> {
        AccessControl::check_role(ctx, MINTER)?;
        Pausable::when_not_paused(ctx)?;
        Token::mint_unchecked(ctx, to, amount)
    }

    pub fn pause(ctx: &mut Context) -> Result<()> {
        AccessControl::check_role(ctx, PAUSER)?;
        Pausable::pause_unchecked(ctx)
    }

    pub fn unpause(ctx: &mut Context) -> Result<()> {
        AccessControl::check_role(ctx, PAUSER)?;
        Pausable::unpause_unchecked(ctx)
    }

    // ── Call data in, bytes out ─────────────────────────────────────────
    /// Runs one call given as bytes: `[method][arguments...]`. This is the
    /// single entry point a VM contract exports, and it works the same
    /// natively, so the byte layout can be tested without any VM.
    ///
    /// Anything wrong with the bytes (unknown method, wrong length) is
    /// `BadInput`. Nothing is run until the arguments have been read in full.
    pub fn dispatch(ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
        let mut args = Reader::new(input);
        let nothing = Vec::new;
        let amount = |value: Amount| Writer::new().amount(value).finish();

        Ok(match args.byte()? {
            method::DEPLOY => {
                let (admin, supply) = (args.address()?, args.amount()?);
                args.end()?;
                Self::deploy(ctx, admin, supply)?;
                nothing()
            }
            method::TRANSFER => {
                let (to, value) = (args.address()?, args.amount()?);
                args.end()?;
                Self::transfer(ctx, to, value)?;
                nothing()
            }
            method::TRANSFER_FROM => {
                let (from, to, value) = (args.address()?, args.address()?, args.amount()?);
                args.end()?;
                Self::transfer_from(ctx, from, to, value)?;
                nothing()
            }
            method::APPROVE => {
                let (spender, value) = (args.address()?, args.amount()?);
                args.end()?;
                Self::approve(ctx, spender, value)?;
                nothing()
            }
            method::BURN => {
                let value = args.amount()?;
                args.end()?;
                Self::burn(ctx, value)?;
                nothing()
            }
            method::MINT => {
                let (to, value) = (args.address()?, args.amount()?);
                args.end()?;
                Self::mint(ctx, to, value)?;
                nothing()
            }
            method::PAUSE => {
                args.end()?;
                Self::pause(ctx)?;
                nothing()
            }
            method::UNPAUSE => {
                args.end()?;
                Self::unpause(ctx)?;
                nothing()
            }
            method::TOTAL_SUPPLY => {
                args.end()?;
                amount(Token::total_supply(ctx)?)
            }
            method::BALANCE_OF => {
                let account = args.address()?;
                args.end()?;
                amount(Token::balance_of(ctx, account)?)
            }
            method::ALLOWANCE => {
                let (owner, spender) = (args.address()?, args.address()?);
                args.end()?;
                amount(Token::allowance(ctx, owner, spender)?)
            }
            method::PAUSED => {
                args.end()?;
                Writer::new().byte(Pausable::paused(ctx)?.into()).finish()
            }
            method::NAME => {
                args.end()?;
                Writer::new().bytes(&Self::metadata(ctx)?.name).finish()
            }
            method::SYMBOL => {
                args.end()?;
                Writer::new().bytes(&Self::metadata(ctx)?.symbol).finish()
            }
            method::DECIMALS => {
                args.end()?;
                Writer::new().byte(Self::metadata(ctx)?.decimals).finish()
            }
            method::DEPLOY_WITH_METADATA => {
                let (admin, supply) = (args.address()?, args.amount()?);
                let (name, symbol, decimals) = (args.bytes()?, args.bytes()?, args.byte()?);
                args.end()?;
                let metadata = Metadata {
                    name: name.to_vec(),
                    symbol: symbol.to_vec(),
                    decimals,
                };
                Self::deploy_with_metadata(ctx, admin, supply, &metadata)?;
                nothing()
            }
            _ => return Err(Error::BadInput),
        })
    }
}
