//! `Pausable`: an emergency stop.
//!
//! Counterpart of OpenZeppelin's `Pausable`.
//!
//! How to use it in a contract:
//!
//! ```text
//! normal call:   Pausable::when_not_paused(ctx)?;          // first line
//! pause call:    AccessControl::check_role(ctx, PAUSER)?;  // decide who may...
//!                Pausable::pause_unchecked(ctx)?;          // ...then pause
//! ```
//!
//! Storage:
//!
//! | Key               | Value                                  |
//! |-------------------|----------------------------------------|
//! | `pausable/paused` | flag (absent = running normally)       |
//!
//! Dev notes:
//! - `Pausable` only remembers the on/off switch. WHO may flip it is your
//!   contract's decision, which is why `pause` and `unpause` are `_unchecked`.
//! - Pausing twice, or unpausing a running contract, is an error rather than a
//!   silent no-op, so a script that thinks it paused something finds out when
//!   it did not.
//! - There is no "pause hook" into other modules (OpenZeppelin's
//!   `ERC20Pausable` overrides an internal function). Here you just call
//!   `when_not_paused` on the line before the thing you want to stop. It is
//!   one line, and you can see it.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
#[allow(unused_imports)]
use crate::prelude::*;

const PAUSED: &[u8] = b"pausable/paused";

pub struct Pausable;

impl Pausable {
    pub fn paused(ctx: &Context) -> Result<bool> {
        ctx.get_bool(&[PAUSED])
    }

    /// Fails if the contract is paused. Put it first in calls that must stop.
    pub fn when_not_paused(ctx: &Context) -> Result<()> {
        match Self::paused(ctx)? {
            true => Err(Error::Paused),
            false => Ok(()),
        }
    }

    /// Fails if the contract is running. For calls only allowed during a pause.
    pub fn when_paused(ctx: &Context) -> Result<()> {
        match Self::paused(ctx)? {
            true => Ok(()),
            false => Err(Error::NotPaused),
        }
    }

    /// Stops the contract. NO permission check: wrap it.
    pub fn pause_unchecked(ctx: &mut Context) -> Result<()> {
        Self::when_not_paused(ctx)?;
        ctx.set_bool(&[PAUSED], true)?;
        let account = ctx.caller();
        ctx.emit(Event::Paused { account })
    }

    /// Restarts the contract. NO permission check: wrap it.
    pub fn unpause_unchecked(ctx: &mut Context) -> Result<()> {
        Self::when_paused(ctx)?;
        ctx.set_bool(&[PAUSED], false)?;
        let account = ctx.caller();
        ctx.emit(Event::Unpaused { account })
    }
}
