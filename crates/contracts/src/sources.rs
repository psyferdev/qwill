//! `Sources`: a contract's source code, on the chain, and who rebuilt it.
//!
//! A built-in contract (see `qwill_chain::sources_address`). Contracts build
//! reproducibly (a pinned toolchain; `qwill contract build`), so anyone can
//! check that some source gives a deployed contract's code: build it, hash the
//! result, compare. This contract is where that is written down.
//!
//! 1. Anyone **publishes** a source bundle for a deployed contract. The
//!    contract notes the code hash the chain holds for it at that moment.
//! 2. Anyone who rebuilt it **attests** to the hash their build gave. The
//!    contract compares it with the noted one, and counts matches and
//!    mismatches. An attester's newer attestation replaces their older one.
//!
//! Nothing here runs a build: builds run on the attesters' own machines
//! (`qwill contract verify`), because a Rust build runs the crate's own code
//! (build scripts, proc macros). What the chain offers is a public record of
//! who says what. Trust in an attestation is trust in its attester.
//!
//! | Method           | # | Arguments                       | Result |
//! |------------------|---|---------------------------------|--------|
//! | `DEPLOY`         | 0 |                                 | |
//! | `PUBLISH`        | 1 | contract (address), bundle (bytes) | id (number) |
//! | `ATTEST`         | 2 | id (number), built hash (bytes, 32) | 1 byte: 1 if it matches |
//! | `COUNT_FOR`      | 8 | contract (address)              | number |
//! | `SOURCE_OF`      | 9 | contract (address), n (number)  | id (number) |
//! | `INFO`           | 10 | id                             | contract, publisher (addresses), code (bytes), slot, size, matches, mismatches, attestations (numbers) |
//! | `BUNDLE`         | 11 | id                             | the bundle (bytes) |
//! | `ATTESTATION`    | 12 | id, n                          | attester (address), built hash (bytes), slot (number) |
//!
//! The bundle (`encode_bundle`): a number of files, then for each its path
//! and its contents (bytes). Paths are relative, `/`-separated, sorted and
//! unique, so the same files always make the same bytes. At most
//! `MAX_BUNDLE` bytes in all: a contract's own crate, not its dependencies
//! (`Cargo.lock` pins those).

use crate::abi::{Reader, Writer};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::types::{Address, MAX_VALUE_LEN};

/// The most a bundle may hold, in bytes.
pub const MAX_BUNDLE: usize = 128 * 1024;
/// The most files in a bundle.
pub const MAX_FILES: usize = 400;
/// The longest path.
pub const MAX_PATH: usize = 200;

pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const PUBLISH: u8 = 1;
    pub const ATTEST: u8 = 2;
    pub const COUNT_FOR: u8 = 8;
    pub const SOURCE_OF: u8 = 9;
    pub const INFO: u8 = 10;
    pub const BUNDLE: u8 = 11;
    pub const ATTESTATION: u8 = 12;
}

const INIT: &[u8] = b"sources";
const NEXT: &[u8] = b"sources/next";
const WHO: &[u8] = b"sources/who";
const CODE: &[u8] = b"sources/code";
const COUNTS: &[u8] = b"sources/counts";
const PIECE: &[u8] = b"sources/piece";
const FOR: &[u8] = b"sources/for";
const FOR_COUNT: &[u8] = b"sources/for-count";
const VOTE: &[u8] = b"sources/vote";
const VOTER: &[u8] = b"sources/voter";

/// What `INFO` tells about a published source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub contract: Address,
    pub publisher: Address,
    /// The contract's code hash when the source was published.
    pub code: [u8; 32],
    pub slot: u64,
    pub size: u64,
    pub matches: u64,
    pub mismatches: u64,
    pub attestations: u64,
}

// ── The bundle ──────────────────────────────────────────────────────────

/// Files as a bundle, sorted by path. Checks them as `decode_bundle` does.
pub fn encode_bundle(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut sorted: Vec<&(String, Vec<u8>)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Writer::new().number(sorted.len() as u64);
    for (path, contents) in sorted {
        out = out.bytes(path.as_bytes()).bytes(contents);
    }
    let bytes = out.finish();
    decode_bundle(&bytes)?;
    Ok(bytes)
}

/// A bundle's files, in order. `BadInput` unless it is at most `MAX_BUNDLE`
/// bytes and `MAX_FILES` files, every path is a safe relative path (no
/// `..`, no leading `/`, no backslash, printable ASCII, at most `MAX_PATH`
/// bytes) in strictly increasing order, and every file is UTF-8 text.
pub fn decode_bundle(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    if bytes.len() > MAX_BUNDLE {
        return Err(Error::BadInput);
    }
    let mut input = Reader::new(bytes);
    let count = input.number()?;
    if count == 0 || count > MAX_FILES as u64 {
        return Err(Error::BadInput);
    }
    let mut files: Vec<(String, Vec<u8>)> = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let path = core::str::from_utf8(input.bytes()?).map_err(|_| Error::BadInput)?;
        let contents = input.bytes()?;
        let safe = (1..=MAX_PATH).contains(&path.len())
            && path
                .bytes()
                .all(|b| (0x21..0x7f).contains(&b) && b != b'\\')
            && path
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..");
        let in_order = files.last().is_none_or(|(last, _)| last.as_str() < path);
        if !safe || !in_order || core::str::from_utf8(contents).is_err() {
            return Err(Error::BadInput);
        }
        files.push((path.to_string(), contents.to_vec()));
    }
    input.end()?;
    Ok(files)
}

// ── The contract ────────────────────────────────────────────────────────

pub struct Sources;

impl Sources {
    pub fn deploy(ctx: &mut Context) -> Result<()> {
        ctx.init_once(INIT)
    }

    /// Publishes `bundle` as the source of `contract`. Returns its id.
    pub fn publish(ctx: &mut Context, contract: Address, bundle: &[u8]) -> Result<u64> {
        decode_bundle(bundle)?;
        let code = ctx.code_of(contract)?.ok_or(Error::NoSuchContract)?;
        let id = number(ctx, &[NEXT])?;
        let me = ctx.caller();
        let slot = ctx.slot();
        let mut who = Vec::with_capacity(52);
        who.extend_from_slice(&contract.0);
        who.extend_from_slice(&me.0);
        who.extend_from_slice(&slot.to_be_bytes());
        who.extend_from_slice(&(bundle.len() as u32).to_be_bytes());
        ctx.set(&[WHO, &id.to_be_bytes()], &who)?;
        ctx.set(&[CODE, &id.to_be_bytes()], &code)?;
        for (index, piece) in (0u32..).zip(bundle.chunks(MAX_VALUE_LEN)) {
            ctx.set(&[PIECE, &id.to_be_bytes(), &index.to_be_bytes()], piece)?;
        }
        let n = number(ctx, &[FOR_COUNT, &contract.0])?;
        ctx.set(&[FOR, &contract.0, &n.to_be_bytes()], &id.to_be_bytes())?;
        ctx.set(&[FOR_COUNT, &contract.0], &(n + 1).to_be_bytes())?;
        ctx.set(&[NEXT], &(id + 1).to_be_bytes())?;
        Ok(id)
    }

    /// Records what the caller's build of source `id` hashed to. Returns
    /// whether it matches the code the source was published for.
    pub fn attest(ctx: &mut Context, id: u64, built: [u8; 32]) -> Result<bool> {
        let info = Self::info(ctx, id)?;
        let me = ctx.caller();
        let matches = built == info.code;
        let (mut good, mut bad, mut count) = (info.matches, info.mismatches, info.attestations);
        match ctx.get(&[VOTE, &id.to_be_bytes(), &me.0])? {
            // A newer word from the same attester replaces the older one.
            Some(old) => {
                let was = old.get(..32) == Some(&info.code[..]);
                if was {
                    good -= 1;
                } else {
                    bad -= 1;
                }
            }
            None => {
                ctx.set(&[VOTER, &id.to_be_bytes(), &count.to_be_bytes()], &me.0)?;
                count += 1;
            }
        }
        if matches {
            good += 1;
        } else {
            bad += 1;
        }
        let mut vote = built.to_vec();
        vote.extend_from_slice(&ctx.slot().to_be_bytes());
        ctx.set(&[VOTE, &id.to_be_bytes(), &me.0], &vote)?;
        let mut counts = Vec::with_capacity(24);
        for n in [good, bad, count] {
            counts.extend_from_slice(&n.to_be_bytes());
        }
        ctx.set(&[COUNTS, &id.to_be_bytes()], &counts)?;
        Ok(matches)
    }

    pub fn info(ctx: &Context, id: u64) -> Result<SourceInfo> {
        let who = ctx.get(&[WHO, &id.to_be_bytes()])?.ok_or(Error::BadInput)?;
        let code: [u8; 32] = ctx
            .get(&[CODE, &id.to_be_bytes()])?
            .and_then(|c| c.try_into().ok())
            .ok_or(Error::CorruptStorage)?;
        let counts = ctx
            .get(&[COUNTS, &id.to_be_bytes()])?
            .unwrap_or(vec![0; 24]);
        if who.len() != 52 || counts.len() != 24 {
            return Err(Error::CorruptStorage);
        }
        let n = |bytes: &[u8]| u64::from_be_bytes(bytes.try_into().unwrap_or_default());
        let address = |bytes: &[u8]| Address::from_slice(bytes).ok_or(Error::CorruptStorage);
        Ok(SourceInfo {
            contract: address(&who[..20])?,
            publisher: address(&who[20..40])?,
            code,
            slot: n(&who[40..48]),
            size: u64::from(u32::from_be_bytes(
                who[48..52].try_into().unwrap_or_default(),
            )),
            matches: n(&counts[..8]),
            mismatches: n(&counts[8..16]),
            attestations: n(&counts[16..]),
        })
    }

    pub fn bundle(ctx: &Context, id: u64) -> Result<Vec<u8>> {
        let size = Self::info(ctx, id)?.size as usize;
        let mut out = Vec::with_capacity(size);
        for index in 0..size.div_ceil(MAX_VALUE_LEN) as u32 {
            let piece = ctx
                .get(&[PIECE, &id.to_be_bytes(), &index.to_be_bytes()])?
                .ok_or(Error::CorruptStorage)?;
            out.extend_from_slice(&piece);
        }
        Ok(out)
    }

    pub fn dispatch(ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
        let mut args = Reader::new(input);
        let number_out = |n: u64| Writer::new().number(n).finish();
        Ok(match args.byte()? {
            method::DEPLOY => {
                args.end()?;
                Self::deploy(ctx)?;
                Vec::new()
            }
            method::PUBLISH => {
                let (contract, bundle) = (args.address()?, args.bytes()?);
                args.end()?;
                number_out(Self::publish(ctx, contract, bundle)?)
            }
            method::ATTEST => {
                let id = args.number()?;
                let built: [u8; 32] = args.bytes()?.try_into().map_err(|_| Error::BadInput)?;
                args.end()?;
                vec![u8::from(Self::attest(ctx, id, built)?)]
            }
            method::COUNT_FOR => {
                let contract = args.address()?;
                args.end()?;
                number_out(number(ctx, &[FOR_COUNT, &contract.0])?)
            }
            method::SOURCE_OF => {
                let (contract, n) = (args.address()?, args.number()?);
                args.end()?;
                ctx.get(&[FOR, &contract.0, &n.to_be_bytes()])?
                    .ok_or(Error::BadInput)?
            }
            method::INFO => {
                let id = args.number()?;
                args.end()?;
                let i = Self::info(ctx, id)?;
                Writer::new()
                    .address(i.contract)
                    .address(i.publisher)
                    .bytes(&i.code)
                    .number(i.slot)
                    .number(i.size)
                    .number(i.matches)
                    .number(i.mismatches)
                    .number(i.attestations)
                    .finish()
            }
            method::BUNDLE => {
                let id = args.number()?;
                args.end()?;
                Writer::new().bytes(&Self::bundle(ctx, id)?).finish()
            }
            method::ATTESTATION => {
                let (id, n) = (args.number()?, args.number()?);
                args.end()?;
                let who = ctx
                    .get(&[VOTER, &id.to_be_bytes(), &n.to_be_bytes()])?
                    .and_then(|w| Address::from_slice(&w))
                    .ok_or(Error::BadInput)?;
                let vote = ctx
                    .get(&[VOTE, &id.to_be_bytes(), &who.0])?
                    .filter(|v| v.len() == 40)
                    .ok_or(Error::CorruptStorage)?;
                Writer::new()
                    .address(who)
                    .bytes(&vote[..32])
                    .number(u64::from_be_bytes(
                        vote[32..].try_into().unwrap_or_default(),
                    ))
                    .finish()
            }
            _ => return Err(Error::BadInput),
        })
    }
}

/// A stored big-endian number, 0 when unset.
fn number(ctx: &Context, key: &[&[u8]]) -> Result<u64> {
    match ctx.get(key)? {
        None => Ok(0),
        Some(bytes) => bytes
            .try_into()
            .map(u64::from_be_bytes)
            .map_err(|_| Error::CorruptStorage),
    }
}
