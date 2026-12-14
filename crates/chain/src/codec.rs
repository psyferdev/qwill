//! A tiny byte builder, used to turn transactions and blocks into the exact
//! bytes that get signed and hashed.
//!
//! Dev notes:
//! - `Put` builds bytes; `Reader` takes them apart again. Only transactions
//!   are decoded so far (a wallet sends one over HTTP as hex). Blocks do not
//!   cross a network yet; add their decoders next to these when they do.
//! - **A decoder must never trust a length.** `Reader::bytes` checks the
//!   announced length against what is actually left, so a few bytes that
//!   claim to be 4 GiB cost nothing and fail cleanly.
//! - Integers are little-endian. Variable-length data is length-prefixed
//!   (u32), so two different values can never encode to the same bytes.

use crate::error::{Error, Result};
use qwill_contracts::Address;

#[derive(Default)]
pub(crate) struct Put(Vec<u8>);

impl Put {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn byte(mut self, value: u8) -> Self {
        self.0.push(value);
        self
    }

    pub fn u32(mut self, value: u32) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u64(mut self, value: u64) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u128(mut self, value: u128) -> Self {
        self.0.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn address(mut self, value: Address) -> Self {
        self.0.extend_from_slice(&value.0);
        self
    }

    /// Fixed-size data, no length prefix.
    pub fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    /// Variable-size data, with a length prefix.
    pub fn bytes(self, bytes: &[u8]) -> Self {
        self.u32(bytes.len() as u32).raw(bytes)
    }

    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}

/// Takes bytes apart in the order `Put` laid them down. Every read says what
/// it was reading, so a short or damaged input is reported as
/// "malformed transaction number", not as a bare "unexpected end".
pub(crate) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    fn take(&mut self, count: usize, what: &'static str) -> Result<&'a [u8]> {
        if self.0.len() < count {
            return Err(Error::Malformed(what));
        }
        let (head, tail) = self.0.split_at(count);
        self.0 = tail;
        Ok(head)
    }

    pub fn byte(&mut self, what: &'static str) -> Result<u8> {
        Ok(self.take(1, what)?[0])
    }

    pub fn u32(&mut self, what: &'static str) -> Result<u32> {
        let raw = self.take(4, what)?;
        Ok(u32::from_le_bytes(raw.try_into().expect("4 bytes")))
    }

    pub fn u64(&mut self, what: &'static str) -> Result<u64> {
        let raw = self.take(8, what)?;
        Ok(u64::from_le_bytes(raw.try_into().expect("8 bytes")))
    }

    pub fn u128(&mut self, what: &'static str) -> Result<u128> {
        let raw = self.take(16, what)?;
        Ok(u128::from_le_bytes(raw.try_into().expect("16 bytes")))
    }

    pub fn address(&mut self, what: &'static str) -> Result<Address> {
        let raw = self.take(qwill_contracts::ADDRESS_LEN, what)?;
        Ok(Address(raw.try_into().expect("address length")))
    }

    /// Length-prefixed data (see `Put::bytes`).
    pub fn take_array<const N: usize>(&mut self, what: &'static str) -> Result<[u8; N]> {
        Ok(self.take(N, what)?.try_into().expect("length"))
    }

    pub fn bytes(&mut self, what: &'static str) -> Result<Vec<u8>> {
        let length = self.u32(what)? as usize;
        Ok(self.take(length, what)?.to_vec())
    }

    /// The input must be used up exactly: leftover bytes mean it was not
    /// what it claimed to be.
    pub fn finish(self, what: &'static str) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error::Malformed(what))
        }
    }
}
