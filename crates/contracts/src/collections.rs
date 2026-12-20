//! `Collections`: make an NFT collection in one call, no code to write.
//!
//! A built-in contract (see `qwill_chain::collections_address`), the
//! counterpart of `Tokens` for NFTs. `CREATE_NFT` makes an [`Nft`](crate::Nft)
//! collection (one-of-a-kind tokens, like ERC-721); `CREATE_EDITIONS` makes
//! an [`Editions`](crate::Editions) collection (tokens in many copies, like
//! ERC-1155). Either way the caller is the new collection's admin and first
//! minter, and the collection is an ordinary contract, called directly.
//!
//! | Method             | # | Args                          | Returns                        |
//! |--------------------|---|-------------------------------|--------------------------------|
//! | `DEPLOY`           | 0 | nft code hash, editions code hash | (setup, once)              |
//! | `CREATE_NFT`       | 1 | name, symbol                  | the collection's address       |
//! | `CREATE_EDITIONS`  | 2 | name, symbol                  | the collection's address       |
//! | `COUNT`            | 8 |                               | u64                            |
//! | `AT`               | 9 | index (u64)                   | address, creator, slot, kind   |
//!
//! `kind` is `KIND_NFT` (0) or `KIND_EDITIONS` (1).
//!
//! Dev notes:
//! - Like `Tokens`, every collection runs code put on the chain once with
//!   the built-ins; making one costs its setup, not an upload. The list
//!   (`COUNT`/`AT`) is how explorers find collections made here; others are
//!   found by their events.

use crate::abi::{Reader, Writer};
use crate::context::Context;
use crate::editions::method as editions_method;
use crate::error::{Error, Result};
use crate::nft::method as nft_method;
#[allow(unused_imports)]
use crate::prelude::*;
use crate::types::Address;
use crate::world::CodeHash;

/// The call-data method numbers (see the table above).
pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const CREATE_NFT: u8 = 1;
    pub const CREATE_EDITIONS: u8 = 2;
    pub const COUNT: u8 = 8;
    pub const AT: u8 = 9;
}

/// A collection of one-of-a-kind tokens (`Nft`).
pub const KIND_NFT: u8 = 0;
/// A collection of editions (`Editions`).
pub const KIND_EDITIONS: u8 = 1;

const INIT: &[u8] = b"collections";
const NFT_CODE: &[u8] = b"collections/nft";
const EDITIONS_CODE: &[u8] = b"collections/editions";
const NEXT: &[u8] = b"collections/next";
const AT: &[u8] = b"collections/at";

/// One collection made here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MadeCollection {
    pub collection: Address,
    pub creator: Address,
    /// The slot it was made in.
    pub slot: u64,
    /// `KIND_NFT` or `KIND_EDITIONS`.
    pub kind: u8,
}

pub struct Collections;

impl Collections {
    pub fn deploy(ctx: &mut Context, nft: CodeHash, editions: CodeHash) -> Result<()> {
        ctx.init_once(INIT)?;
        ctx.set(&[NFT_CODE], &nft)?;
        ctx.set(&[EDITIONS_CODE], &editions)
    }

    /// Makes a collection of `kind`; see the module notes.
    pub fn create(ctx: &mut Context, kind: u8, name: &[u8], symbol: &[u8]) -> Result<Address> {
        let (key, setup) = match kind {
            KIND_NFT => (NFT_CODE, nft_method::DEPLOY),
            KIND_EDITIONS => (EDITIONS_CODE, editions_method::DEPLOY),
            _ => return Err(Error::BadInput),
        };
        let code: CodeHash = ctx
            .get(&[key])?
            .and_then(|c| c.try_into().ok())
            .ok_or(Error::CorruptStorage)?;
        let index = Self::count(ctx)?;
        let creator = ctx.caller();
        let init = Writer::new()
            .byte(setup)
            .address(creator)
            .bytes(name)
            .bytes(symbol)
            .finish();
        let collection = ctx.deploy(code, index, &init, 0, &[])?;
        let mut record = Vec::with_capacity(49);
        record.extend_from_slice(&collection.0);
        record.extend_from_slice(&creator.0);
        record.extend_from_slice(&ctx.slot().to_be_bytes());
        record.push(kind);
        ctx.set(&[AT, &index.to_be_bytes()], &record)?;
        let next = index.checked_add(1).ok_or(Error::Overflow)?;
        ctx.set(&[NEXT], &next.to_be_bytes())?;
        Ok(collection)
    }

    /// How many collections were made here.
    pub fn count(ctx: &Context) -> Result<u64> {
        crate::nft::number(ctx, &[NEXT])
    }

    /// The `index`th collection made here (from 0).
    pub fn at(ctx: &Context, index: u64) -> Result<MadeCollection> {
        let record = ctx
            .get(&[AT, &index.to_be_bytes()])?
            .ok_or(Error::BadInput)?;
        if record.len() != 49 {
            return Err(Error::CorruptStorage);
        }
        let address = |bytes: &[u8]| Address::from_slice(bytes).ok_or(Error::CorruptStorage);
        Ok(MadeCollection {
            collection: address(&record[..20])?,
            creator: address(&record[20..40])?,
            slot: u64::from_be_bytes(
                record[40..48]
                    .try_into()
                    .map_err(|_| Error::CorruptStorage)?,
            ),
            kind: record[48],
        })
    }

    pub fn dispatch(ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
        let mut args = Reader::new(input);
        Ok(match args.byte()? {
            method::DEPLOY => {
                let nft: CodeHash = args.bytes()?.try_into().map_err(|_| Error::BadInput)?;
                let editions: CodeHash = args.bytes()?.try_into().map_err(|_| Error::BadInput)?;
                args.end()?;
                Self::deploy(ctx, nft, editions)?;
                Vec::new()
            }
            m @ (method::CREATE_NFT | method::CREATE_EDITIONS) => {
                let (name, symbol) = (args.bytes()?, args.bytes()?);
                args.end()?;
                let kind = if m == method::CREATE_NFT {
                    KIND_NFT
                } else {
                    KIND_EDITIONS
                };
                let collection = Self::create(ctx, kind, name, symbol)?;
                Writer::new().address(collection).finish()
            }
            method::COUNT => {
                args.end()?;
                Writer::new().number(Self::count(ctx)?).finish()
            }
            method::AT => {
                let index = args.number()?;
                args.end()?;
                let made = Self::at(ctx, index)?;
                Writer::new()
                    .address(made.collection)
                    .address(made.creator)
                    .number(made.slot)
                    .byte(made.kind)
                    .finish()
            }
            _ => return Err(Error::BadInput),
        })
    }
}
