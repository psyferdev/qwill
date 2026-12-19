//! `Tokens`: make a token in one call, no code to write.
//!
//! A built-in contract (see `qwill_chain::tokens_address`). `create` makes a
//! new [`ManagedToken`](crate::ManagedToken) contract at its own address,
//! with the caller as its admin (it may mint, pause and hand out those
//! roles), the given name, symbol and decimals, and the initial supply in the
//! caller's balance. The new token is an ordinary contract: it is called
//! directly, not through this one.
//!
//! | Method          | Args                                    | Returns            |
//! |-----------------|-----------------------------------------|--------------------|
//! | `DEPLOY` 0      | token code hash (32 bytes)              | (setup, once)      |
//! | `CREATE` 1      | name, symbol, decimals (u8), supply     | the token address  |
//! | `COUNT` 8       |                                         | u64                |
//! | `AT` 9          | index (u64)                             | address, creator, slot |
//!
//! Dev notes:
//! - **Every token runs the same code**, put on the chain once with the
//!   built-ins; `create` only deploys a new contract running it (like
//!   CREATE2, salted with the token's number), so making a token costs gas
//!   for its setup, not for uploading code.
//! - **The list** (`COUNT`/`AT`) is how wallets and explorers find tokens
//!   made here. Tokens deployed as their own code are found by their
//!   `Transfer` events instead.
//! - **No check on names.** Two tokens may share a name or symbol, like on
//!   any chain: the address is what identifies a token. `Metadata::check`
//!   keeps out control characters and look-alike symbols.

use crate::abi::{Reader, Writer};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::managed_token::method as token_method;
use crate::token::Metadata;
use crate::types::{Address, Amount};
use crate::world::CodeHash;

/// The call-data method numbers (see the table above).
pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const CREATE: u8 = 1;
    pub const COUNT: u8 = 8;
    pub const AT: u8 = 9;
}

const INIT: &[u8] = b"tokens";
const CODE: &[u8] = b"tokens/code";
const NEXT: &[u8] = b"tokens/next";
const AT: &[u8] = b"tokens/at";

/// One token made here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub token: Address,
    pub creator: Address,
    /// The slot it was made in.
    pub slot: u64,
}

pub struct Tokens;

impl Tokens {
    pub fn deploy(ctx: &mut Context, code: CodeHash) -> Result<()> {
        ctx.init_once(INIT)?;
        ctx.set(&[CODE], &code)
    }

    /// Makes a token; see the module notes. Returns its address.
    pub fn create(ctx: &mut Context, metadata: &Metadata, supply: Amount) -> Result<Address> {
        metadata.check()?;
        let code: CodeHash = ctx
            .get(&[CODE])?
            .and_then(|c| c.try_into().ok())
            .ok_or(Error::CorruptStorage)?;
        let index = Self::count(ctx)?;
        let creator = ctx.caller();
        let init = Writer::new()
            .byte(token_method::DEPLOY_WITH_METADATA)
            .address(creator)
            .amount(supply)
            .bytes(&metadata.name)
            .bytes(&metadata.symbol)
            .byte(metadata.decimals)
            .finish();
        let token = ctx.deploy(code, index, &init, 0, &[])?;
        let slot = ctx.slot();
        let mut record = Vec::with_capacity(48);
        record.extend_from_slice(&token.0);
        record.extend_from_slice(&creator.0);
        record.extend_from_slice(&slot.to_be_bytes());
        ctx.set(&[AT, &index.to_be_bytes()], &record)?;
        let next = index.checked_add(1).ok_or(Error::Overflow)?;
        ctx.set(&[NEXT], &next.to_be_bytes())?;
        Ok(token)
    }

    /// How many tokens were made here.
    pub fn count(ctx: &Context) -> Result<u64> {
        match ctx.get(&[NEXT])? {
            None => Ok(0),
            Some(bytes) => bytes
                .try_into()
                .map(u64::from_be_bytes)
                .map_err(|_| Error::CorruptStorage),
        }
    }

    /// The `index`th token made here (from 0).
    pub fn at(ctx: &Context, index: u64) -> Result<Made> {
        let record = ctx
            .get(&[AT, &index.to_be_bytes()])?
            .ok_or(Error::BadInput)?;
        if record.len() != 48 {
            return Err(Error::CorruptStorage);
        }
        let address = |bytes: &[u8]| Address::from_slice(bytes).ok_or(Error::CorruptStorage);
        Ok(Made {
            token: address(&record[..20])?,
            creator: address(&record[20..40])?,
            slot: u64::from_be_bytes(record[40..].try_into().map_err(|_| Error::CorruptStorage)?),
        })
    }

    pub fn dispatch(ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
        let mut args = Reader::new(input);
        Ok(match args.byte()? {
            method::DEPLOY => {
                let code: CodeHash = args.bytes()?.try_into().map_err(|_| Error::BadInput)?;
                args.end()?;
                Self::deploy(ctx, code)?;
                Vec::new()
            }
            method::CREATE => {
                let (name, symbol, decimals) = (args.bytes()?, args.bytes()?, args.byte()?);
                let supply = args.amount()?;
                args.end()?;
                let metadata = Metadata {
                    name: name.to_vec(),
                    symbol: symbol.to_vec(),
                    decimals,
                };
                let token = Self::create(ctx, &metadata, supply)?;
                Writer::new().address(token).finish()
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
                    .address(made.token)
                    .address(made.creator)
                    .number(made.slot)
                    .finish()
            }
            _ => return Err(Error::BadInput),
        })
    }
}
