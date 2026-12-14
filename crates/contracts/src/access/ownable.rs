//! `Ownable`: one account is in charge.
//!
//! Counterpart of OpenZeppelin's `Ownable`.
//!
//! How to use it in a contract:
//!
//! ```text
//! deploy:        Ownable::init(ctx, owner)?;
//! guarded call:  Ownable::only_owner(ctx)?;      // first line, like a modifier
//! ```
//!
//! Storage (all under the label `ownable`):
//!
//! | Key             | Value                        |
//! |-----------------|------------------------------|
//! | `ownable/owner` | the owner's address          |
//!
//! Dev notes:
//! - `Ownable` is a zero-sized type used as a namespace. All state lives in
//!   `Context`, so there is nothing to construct and nothing to forget to
//!   save.
//! - Ownership can be **renounced**. After that the owner is `Address::ZERO`,
//!   `only_owner` fails for everyone, and nobody can ever call the guarded
//!   functions again. That is the point (it is how a contract becomes
//!   "trustless"), but it is permanent.
//! - Ownership moves in ONE step here, like OpenZeppelin 4. If you fear
//!   typos in the new address, write a two-step handover (`propose` then
//!   `accept`) in your own contract. A typo means the contract is gone for good.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::Address;

const INIT: &[u8] = b"ownable";
const OWNER: &[u8] = b"ownable/owner";

pub struct Ownable;

impl Ownable {
    /// Sets the first owner. Call from `deploy`; works once.
    pub fn init(ctx: &mut Context, owner: Address) -> Result<()> {
        ctx.init_once(INIT)?;
        Self::set_owner(ctx, owner)
    }

    /// The current owner; `Address::ZERO` if ownership was renounced.
    pub fn owner(ctx: &Context) -> Result<Address> {
        Ok(ctx.get_address(&[OWNER])?.unwrap_or(Address::ZERO))
    }

    /// Fails unless the caller is the owner. Put it first in guarded calls.
    pub fn only_owner(ctx: &Context) -> Result<()> {
        let owner = Self::owner(ctx)?;
        let caller = ctx.caller();
        if owner.is_zero() || owner != caller {
            return Err(Error::NotOwner { caller });
        }
        Ok(())
    }

    /// Hands the contract to someone else. Owner only.
    pub fn transfer_ownership(ctx: &mut Context, new_owner: Address) -> Result<()> {
        Self::only_owner(ctx)?;
        Self::set_owner(ctx, new_owner)
    }

    /// Gives the contract up for good. Owner only. Cannot be undone.
    pub fn renounce_ownership(ctx: &mut Context) -> Result<()> {
        Self::only_owner(ctx)?;
        Self::write_owner(ctx, Address::ZERO)
    }

    /// Checks the new owner is a real address, then writes it.
    fn set_owner(ctx: &mut Context, new_owner: Address) -> Result<()> {
        if new_owner.is_zero() {
            return Err(Error::ZeroAddress);
        }
        Self::write_owner(ctx, new_owner)
    }

    fn write_owner(ctx: &mut Context, new_owner: Address) -> Result<()> {
        let previous = Self::owner(ctx)?;
        ctx.set_address(&[OWNER], new_owner)?;
        ctx.emit(Event::OwnershipTransferred {
            previous,
            new: new_owner,
        })
    }
}
