//! Typed helpers on `Context`, built only from its raw operations
//! (`get`, `set`, `delete`). They are shared by the native Context and the
//! VM guest's Context, so a contract reads and writes the same bytes in both.
//!
//! Dev notes:
//! - **Zero is the default, and zero is never stored.** Numbers and flags are
//!   deleted instead of being written as 0 / false. Addresses are the
//!   exception: they are always stored, so "set to nobody" (a renounced
//!   owner) stays different from "never set".
//! - Numbers are 16 big-endian bytes. A varint would be smaller for small
//!   balances; it is a possible later saving, and a one-file change here.

use crate::context::Context;
use crate::error::{Error, Result};
#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::{Address, Amount};

/// Label used by `init_once`.
const INIT: &[u8] = b"init";

impl Context<'_> {
    // ── Run-once guard ──────────────────────────────────────────────────
    /// Succeeds the first time it is called with `label`, fails every time
    /// after. Put it at the top of your `deploy` function so it cannot be run
    /// twice, even by accident.
    ///
    /// Why not "check whether the owner is set"? Because an owner can renounce
    /// ownership, which would make the contract look brand new and let anyone
    /// claim it. A separate flag cannot be undone.
    pub fn init_once(&mut self, label: &[u8]) -> Result<()> {
        if self.get_bool(&[INIT, label])? {
            return Err(Error::AlreadyInitialized);
        }
        self.set_bool(&[INIT, label], true)
    }

    // ── Numbers ─────────────────────────────────────────────────────────
    /// A number, 0 if missing.
    pub fn get_u128(&self, parts: &[&[u8]]) -> Result<Amount> {
        match self.get(parts)? {
            None => Ok(0),
            Some(bytes) => {
                let array = bytes.try_into().map_err(|_| Error::CorruptStorage)?;
                Ok(Amount::from_be_bytes(array))
            }
        }
    }

    /// Stores a number. Zero deletes the key (zero is the default).
    pub fn set_u128(&mut self, parts: &[&[u8]], value: Amount) -> Result<()> {
        match value {
            0 => self.delete(parts),
            _ => self.set(parts, &value.to_be_bytes()),
        }
    }

    // ── Flags ───────────────────────────────────────────────────────────
    /// A flag, `false` if missing.
    pub fn get_bool(&self, parts: &[&[u8]]) -> Result<bool> {
        match self.get(parts)?.as_deref() {
            None => Ok(false),
            Some([1]) => Ok(true),
            Some(_) => Err(Error::CorruptStorage),
        }
    }

    /// Stores a flag. `false` deletes the key (false is the default).
    pub fn set_bool(&mut self, parts: &[&[u8]], value: bool) -> Result<()> {
        match value {
            false => self.delete(parts),
            true => self.set(parts, &[1]),
        }
    }

    // ── Addresses ───────────────────────────────────────────────────────
    /// An address, or `None` if never set.
    pub fn get_address(&self, parts: &[&[u8]]) -> Result<Option<Address>> {
        match self.get(parts)? {
            None => Ok(None),
            Some(bytes) => Address::from_slice(&bytes)
                .map(Some)
                .ok_or(Error::CorruptStorage),
        }
    }

    pub fn set_address(&mut self, parts: &[&[u8]], value: Address) -> Result<()> {
        self.set(parts, &value.0)
    }
}
