//! `AccessControl`: named roles, each held by any number of accounts.
//!
//! Counterpart of OpenZeppelin's `AccessControl`.
//!
//! How to use it in a contract:
//!
//! ```text
//! const MINTER: Role = Role::new("MINTER");
//!
//! deploy:        AccessControl::grant_role_unchecked(ctx, DEFAULT_ADMIN, admin)?;
//!                AccessControl::grant_role_unchecked(ctx, MINTER, admin)?;
//! guarded call:  AccessControl::check_role(ctx, MINTER)?;   // first line
//! ```
//!
//! Storage:
//!
//! | Key                                | Value                      |
//! |------------------------------------|----------------------------|
//! | `roles/member`, role name, account | flag (absent = not a member) |
//!
//! Dev notes:
//! - **Who can grant a role?** Only holders of [`DEFAULT_ADMIN`]. OpenZeppelin
//!   lets each role name a different admin role. We left that out on
//!   purpose: it is rarely used, and "the admin manages everyone" fits in
//!   one sentence. Add it only when you have a real need.
//! - Granting a role someone already holds (or revoking one they lack) does
//!   nothing and emits no event, so the event log is a true history.
//! - **Do not lose the last admin.** If every holder of `DEFAULT_ADMIN`
//!   renounces, nobody can ever grant or revoke again. The library does not
//!   stop you; it is a legitimate way to freeze a contract's permissions.
//! - Functions ending in `_unchecked` skip the permission check. They exist
//!   for `deploy` and for your own guarded wrappers. Never expose one as-is.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::{Address, Role};

/// Can grant and revoke every role. Give it to whoever deploys the contract.
pub const DEFAULT_ADMIN: Role = Role::new("DEFAULT_ADMIN");

const MEMBER: &[u8] = b"roles/member";

pub struct AccessControl;

impl AccessControl {
    // ── Queries ─────────────────────────────────────────────────────────
    pub fn has_role(ctx: &Context, role: Role, account: Address) -> Result<bool> {
        ctx.get_bool(&[MEMBER, role.as_bytes(), &account.0])
    }

    /// Fails unless the caller holds `role`. Put it first in guarded calls.
    pub fn check_role(ctx: &Context, role: Role) -> Result<()> {
        let account = ctx.caller();
        if Self::has_role(ctx, role, account)? {
            Ok(())
        } else {
            Err(Error::MissingRole { account, role })
        }
    }

    // ── Admin actions (checked) ─────────────────────────────────────────
    /// Gives `account` the role. Caller must hold `DEFAULT_ADMIN`.
    pub fn grant_role(ctx: &mut Context, role: Role, account: Address) -> Result<()> {
        Self::check_role(ctx, DEFAULT_ADMIN)?;
        Self::grant_role_unchecked(ctx, role, account)
    }

    /// Takes the role away. Caller must hold `DEFAULT_ADMIN`.
    pub fn revoke_role(ctx: &mut Context, role: Role, account: Address) -> Result<()> {
        Self::check_role(ctx, DEFAULT_ADMIN)?;
        Self::revoke_role_unchecked(ctx, role, account)
    }

    /// Gives up one of your own roles. The `account` argument exists so a
    /// mistaken call (meant for someone else) fails loudly instead of
    /// quietly stripping your own permission.
    pub fn renounce_role(ctx: &mut Context, role: Role, account: Address) -> Result<()> {
        if account != ctx.caller() {
            return Err(Error::CanOnlyRenounceForSelf);
        }
        Self::revoke_role_unchecked(ctx, role, account)
    }

    // ── Unchecked (for deploy and your own wrappers) ────────────────────
    pub fn grant_role_unchecked(ctx: &mut Context, role: Role, account: Address) -> Result<()> {
        if Self::has_role(ctx, role, account)? {
            return Ok(());
        }
        ctx.set_bool(&[MEMBER, role.as_bytes(), &account.0], true)?;
        let sender = ctx.caller();
        ctx.emit(Event::RoleGranted {
            role,
            account,
            sender,
        })
    }

    pub fn revoke_role_unchecked(ctx: &mut Context, role: Role, account: Address) -> Result<()> {
        if !Self::has_role(ctx, role, account)? {
            return Ok(());
        }
        ctx.set_bool(&[MEMBER, role.as_bytes(), &account.0], false)?;
        let sender = ctx.caller();
        ctx.emit(Event::RoleRevoked {
            role,
            account,
            sender,
        })
    }
}
