//! The small value types every contract shares.

#[allow(unused_imports)]
use crate::prelude::*;
use std::fmt;

// ── Settings ────────────────────────────────────────────────────────────
/// Bytes in an address. 20 matches Ethereum and gives 2^80 work for a
/// quantum attacker to find a second key with the same address. Shorter
/// addresses save space on every transaction but weaken that margin; this is
/// the one place to change it.
pub const ADDRESS_LEN: usize = 20;

/// Longest allowed role name, in bytes.
pub const MAX_ROLE_LEN: usize = 32;

/// Longest value a contract may store under one key, in bytes. Every value in
/// this crate is at most `ADDRESS_LEN` or 16 bytes; the cap exists so a VM
/// guest can read any value back into a small fixed buffer.
pub const MAX_VALUE_LEN: usize = 64;

// ── Amount ──────────────────────────────────────────────────────────────
/// A token quantity. `u128` is plenty (3.4e38) and every operation on it is
/// checked, so there is no SafeMath library: Rust already refuses to wrap
/// silently when you use `checked_add` / `checked_sub`.
pub type Amount = u128;

// ── Address ─────────────────────────────────────────────────────────────
/// Who is calling, or who owns something.
///
/// On the real chain an address is a hash of a public key. This crate only
/// needs it to be a fixed-size, comparable value, so it does not hash.
///
/// `Address::ZERO` means "nobody". Like Solidity's `address(0)`, it appears in
/// events as the source of a mint and the destination of a burn, and contracts
/// refuse to send tokens or ownership to it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Address(pub [u8; ADDRESS_LEN]);

impl Address {
    pub const ZERO: Address = Address([0; ADDRESS_LEN]);

    /// An address with every byte set to `byte`. Handy for tests and examples.
    pub const fn from_byte(byte: u8) -> Self {
        Self([byte; ADDRESS_LEN])
    }

    /// `None` unless `bytes` is exactly `ADDRESS_LEN` long.
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        let array: [u8; ADDRESS_LEN] = bytes.try_into().ok()?;
        Some(Self(array))
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x")?;
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

// ── Role ────────────────────────────────────────────────────────────────
/// A named permission, for `AccessControl`. Declare roles as constants:
///
/// ```
/// use qwill_contracts::Role;
/// const MINTER: Role = Role::new("MINTER");
/// ```
///
/// Dev note: the name is stored inline (not as a `&'static str`) so a role can
/// be rebuilt from bytes. That is what lets events cross the VM boundary and
/// come back as real `Event` values.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Role {
    name: [u8; MAX_ROLE_LEN],
    len: u8,
}

impl Role {
    /// Fails to compile (when used in a `const`) if the name is too long.
    pub const fn new(name: &str) -> Self {
        let bytes = name.as_bytes();
        assert!(bytes.len() <= MAX_ROLE_LEN, "role name too long");
        let mut padded = [0u8; MAX_ROLE_LEN];
        let mut i = 0;
        while i < bytes.len() {
            padded[i] = bytes[i];
            i += 1;
        }
        Self {
            name: padded,
            len: bytes.len() as u8,
        }
    }

    /// `None` if `bytes` is longer than `MAX_ROLE_LEN`.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_ROLE_LEN {
            return None;
        }
        let mut name = [0u8; MAX_ROLE_LEN];
        name[..bytes.len()].copy_from_slice(bytes);
        Some(Self {
            name,
            len: bytes.len() as u8,
        })
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.name[..usize::from(self.len)]
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(self.as_bytes()))
    }
}

impl fmt::Debug for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Role({self})")
    }
}
