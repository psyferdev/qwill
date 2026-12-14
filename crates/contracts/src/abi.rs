//! The byte encoding contracts use at their edges: call data going in, results
//! and events coming out. The VM and wallets speak this, nobody else.
//!
//! | Type    | Bytes                                         |
//! |---------|-----------------------------------------------|
//! | byte    | 1                                             |
//! | Address | 20 (`ADDRESS_LEN`), as is                     |
//! | Amount  | 16, big endian                                |
//! | Role    | 1 length byte, then that many name bytes      |
//! | number  | 8, big endian (a `u64`: ids, slots, lengths)   |
//! | bytes   | 4-byte big-endian length, then that many bytes |
//!
//! Dev notes:
//! - Fixed widths and no padding keep call data as small as it can be, which
//!   is the point of this chain. There is no self-describing format (no field
//!   names, no types on the wire). Both sides must agree on the layout, and the
//!   layout lives next to each contract's `dispatch` function.
//! - `Reader` refuses to run off the end and `end()` refuses leftover bytes,
//!   so a call with too few or too many arguments fails with `BadInput`
//!   instead of being half-understood.

use crate::error::{Error, Result};
#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::{Address, Amount, Role, ADDRESS_LEN};

// ── Reading ─────────────────────────────────────────────────────────────
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    pub fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn address(&mut self) -> Result<Address> {
        Address::from_slice(self.take(ADDRESS_LEN)?).ok_or(Error::BadInput)
    }

    pub fn amount(&mut self) -> Result<Amount> {
        let bytes = self.take(16)?.try_into().map_err(|_| Error::BadInput)?;
        Ok(Amount::from_be_bytes(bytes))
    }

    pub fn role(&mut self) -> Result<Role> {
        let len = usize::from(self.byte()?);
        Role::from_bytes(self.take(len)?).ok_or(Error::BadInput)
    }

    /// A `u64`, 8 bytes big endian.
    pub fn number(&mut self) -> Result<u64> {
        let bytes = self.take(8)?.try_into().map_err(|_| Error::BadInput)?;
        Ok(u64::from_be_bytes(bytes))
    }

    /// A run of bytes: a 4-byte big-endian length, then that many bytes. A
    /// length that runs past the end of the call data is `BadInput`, so a
    /// lying length cannot make anything allocate.
    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.take(4)?.try_into().map_err(|_| Error::BadInput)?;
        self.take(u32::from_be_bytes(len) as usize)
    }

    /// Succeeds only if every byte was consumed.
    pub fn end(self) -> Result<()> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(Error::BadInput)
        }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        if self.rest.len() < count {
            return Err(Error::BadInput);
        }
        let (head, tail) = self.rest.split_at(count);
        self.rest = tail;
        Ok(head)
    }
}

// ── Writing ─────────────────────────────────────────────────────────────
/// Builds call data or results. Chain the calls, then `finish()`:
///
/// ```
/// use qwill_contracts::{Address, Writer};
/// let data = Writer::new().byte(1).address(Address::from_byte(7)).amount(5).finish();
/// assert_eq!(data.len(), 1 + 20 + 16);
/// ```
#[derive(Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn byte(mut self, value: u8) -> Self {
        self.0.push(value);
        self
    }

    pub fn address(mut self, value: Address) -> Self {
        self.0.extend_from_slice(&value.0);
        self
    }

    pub fn amount(mut self, value: Amount) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }

    pub fn role(mut self, value: Role) -> Self {
        let name = value.as_bytes();
        self.0.push(name.len() as u8); // at most MAX_ROLE_LEN, so it fits
        self.0.extend_from_slice(name);
        self
    }

    pub fn number(mut self, value: u64) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }

    /// A length, then the bytes. Call data is far smaller than 4 GiB, which
    /// the contracts that use this check before they get here.
    pub fn bytes(mut self, value: &[u8]) -> Self {
        let len = u32::try_from(value.len()).expect("bytes are shorter than 4 GiB");
        self.0.extend_from_slice(&len.to_be_bytes());
        self.0.extend_from_slice(value);
        self
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}
