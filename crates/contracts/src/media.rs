//! `Media`: pictures, video and sound, paid for on the chain and kept beside it.
//!
//! The chain never holds the file. It holds a **CID** (the file's content
//! hash, in the form IPFS uses), who added it, how big it is and what type it
//! is. The file itself sits in the node's media store, and small ones can also
//! live on IPFS. Anyone can check a file against its CID, so it does not
//! matter where the bytes come from.
//!
//! | Job                        | Function             |
//! |----------------------------|----------------------|
//! | pay for a file             | [`Media::add`]       |
//! | look one up                | [`Media::info`]      |
//! | list what someone added    | [`Media::by_owner`]  |
//!
//! Call data (see `abi.rs`; never renumber a method):
//!
//! | Method     | # | Arguments                                   | Result |
//! |------------|---|---------------------------------------------|--------|
//! | `DEPLOY`   | 0 |                                             | |
//! | `ADD`      | 1 | cid (bytes, 36), size (number), type (bytes) | |
//! | `INFO`     | 8 | cid (bytes)                                 | 1 byte (1 if known), then owner (address), size, slot (numbers), type (bytes) |
//! | `BY_OWNER` | 9 | who (address), start, count (numbers)       | how many they have (number), then that many CIDs (bytes), newest first |
//!
//! Dev notes:
//! - **The CID** is CIDv1, `raw` codec, sha2-256: the bytes `01 55 12 20`
//!   then the 32-byte SHA-256 of the whole file. Written as text it is
//!   `b` + base32 (it starts `bafkrei`). For a file of up to `IPFS_BLOCK`
//!   bytes this is exactly the CID IPFS gives a single raw block, so the same
//!   file can be fetched from IPFS. Bigger files keep the same kind of CID as
//!   a name, but only Qwill nodes serve them.
//! - **The fee is by size**, through gas like everything else:
//!   `GAS_PER_KIB` for each KiB, rounded up. Files are capped at
//!   `MAX_FILE_BYTES` so the gas fits in one transaction (`MAX_TX_GAS`).
//! - **Adding is once per file.** The same bytes always make the same CID,
//!   so a second `ADD` is refused (`MediaExists`): use the CID that is there.
//! - **Types** are the ones a browser shows by itself: `image/`, `video/`,
//!   `audio/`, `font/` and `application/pdf`. The node serves files with the
//!   type stored here, never one it guessed.
//! - Nothing is ever deleted from the chain. Whether a node keeps the bytes
//!   is the node's choice; the record of who added what stays.

use crate::abi::{Reader, Writer};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
use crate::types::Address;

// ── Settings ────────────────────────────────────────────────────────────
/// The largest file, in bytes (32 MiB).
pub const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Gas for each KiB of a file. At 32 MiB that is 819,200 gas.
pub const GAS_PER_KIB: u64 = 25;
/// The largest file IPFS takes as one block, so the biggest the node puts
/// on IPFS (1 MiB).
pub const IPFS_BLOCK: u64 = 1024 * 1024;
/// The longest type, like `image/webp`.
pub const MAX_TYPE_LEN: usize = 64;
/// How a CID starts: version 1, `raw`, sha2-256, 32 bytes.
pub const CID_PREFIX: [u8; 4] = [0x01, 0x55, 0x12, 0x20];
pub const CID_LEN: usize = 36;
/// Most CIDs one `BY_OWNER` call returns.
pub const MAX_PAGE: u64 = 100;
/// The kinds of file a browser shows by itself.
pub const ALLOWED_TYPES: [&str; 5] = ["image/", "video/", "audio/", "font/", "application/pdf"];

pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const ADD: u8 = 1;
    pub const INFO: u8 = 8;
    pub const BY_OWNER: u8 = 9;
}

// ── Storage labels ──────────────────────────────────────────────────────
const INIT: &[u8] = b"media";
const FILE: &[u8] = b"media/file";
const OWNER_COUNT: &[u8] = b"media/owner/count";
const OWNER_AT: &[u8] = b"media/owner/file";

/// What the chain knows about a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaInfo {
    pub owner: Address,
    pub size: u64,
    pub slot: u64,
    pub kind: Vec<u8>,
}

impl MediaInfo {
    fn encode(&self) -> Vec<u8> {
        Writer::new()
            .address(self.owner)
            .number(self.size)
            .number(self.slot)
            .bytes(&self.kind)
            .finish()
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let info = Self {
            owner: r.address().map_err(|_| Error::CorruptStorage)?,
            size: r.number().map_err(|_| Error::CorruptStorage)?,
            slot: r.number().map_err(|_| Error::CorruptStorage)?,
            kind: r.bytes().map_err(|_| Error::CorruptStorage)?.to_vec(),
        };
        r.end().map_err(|_| Error::CorruptStorage)?;
        Ok(info)
    }
}

/// `BadInput` unless `cid` is a CIDv1 raw sha2-256.
pub fn check_cid(cid: &[u8]) -> Result<()> {
    if cid.len() == CID_LEN && cid[..4] == CID_PREFIX {
        Ok(())
    } else {
        Err(Error::BadInput)
    }
}

/// `BadInput` unless `kind` is a lowercase type a browser shows by itself.
pub fn check_type(kind: &[u8]) -> Result<()> {
    let ok_chars = kind
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"/.+-".contains(b));
    let Ok(text) = std::str::from_utf8(kind) else {
        return Err(Error::BadInput);
    };
    let allowed = ALLOWED_TYPES.iter().any(|prefix| {
        if prefix.ends_with('/') {
            text.len() > prefix.len() && text.starts_with(prefix)
        } else {
            text == *prefix
        }
    });
    if kind.len() <= MAX_TYPE_LEN && ok_chars && allowed && text.matches('/').count() == 1 {
        Ok(())
    } else {
        Err(Error::BadInput)
    }
}

/// The gas a file of `size` bytes burns on top of the call itself.
pub const fn file_gas(size: u64) -> u64 {
    size.div_ceil(1024) * GAS_PER_KIB
}

pub struct Media;

impl Media {
    pub fn deploy(ctx: &mut Context) -> Result<()> {
        ctx.init_once(INIT)
    }

    /// Pays for a file and records it under the caller's name.
    pub fn add(ctx: &mut Context, cid: &[u8], size: u64, kind: &[u8]) -> Result<()> {
        check_cid(cid)?;
        check_type(kind)?;
        if size == 0 || size > MAX_FILE_BYTES {
            return Err(Error::BadInput);
        }
        let digest = &cid[4..];
        if ctx.get(&[FILE, digest])?.is_some() {
            return Err(Error::MediaExists);
        }
        ctx.consume_gas(file_gas(size))?;
        let owner = ctx.caller();
        let info = MediaInfo {
            owner,
            size,
            slot: ctx.slot(),
            kind: kind.to_vec(),
        };
        ctx.set(&[FILE, digest], &info.encode())?;
        let count = read_count(ctx, &owner)?;
        ctx.set(&[OWNER_AT, &owner.0, &count.to_be_bytes()], digest)?;
        ctx.set(&[OWNER_COUNT, &owner.0], &(count + 1).to_be_bytes())?;
        ctx.emit(Event::MediaAdded { owner, size })
    }

    pub fn info(ctx: &Context, cid: &[u8]) -> Result<Option<MediaInfo>> {
        check_cid(cid)?;
        ctx.get(&[FILE, &cid[4..]])?
            .map(|bytes| MediaInfo::decode(&bytes))
            .transpose()
    }

    /// How many files `who` added, and up to `count` of their CIDs from
    /// `start` (0 = the newest).
    pub fn by_owner(
        ctx: &Context,
        who: Address,
        start: u64,
        count: u64,
    ) -> Result<(u64, Vec<Vec<u8>>)> {
        let total = read_count(ctx, &who)?;
        let mut out = Vec::new();
        let mut i = start;
        while i < total && (out.len() as u64) < count.min(MAX_PAGE) {
            let at = total - 1 - i;
            let digest = ctx
                .get(&[OWNER_AT, &who.0, &at.to_be_bytes()])?
                .ok_or(Error::CorruptStorage)?;
            let mut cid = CID_PREFIX.to_vec();
            cid.extend_from_slice(&digest);
            out.push(cid);
            i += 1;
        }
        Ok((total, out))
    }

    pub fn dispatch(ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
        let mut args = Reader::new(input);
        let out = match args.byte()? {
            method::DEPLOY => {
                args.end()?;
                Self::deploy(ctx)?;
                Vec::new()
            }
            method::ADD => {
                let (cid, size, kind) = (args.bytes()?, args.number()?, args.bytes()?);
                args.end()?;
                Self::add(ctx, cid, size, kind)?;
                Vec::new()
            }
            method::INFO => {
                let cid = args.bytes()?;
                args.end()?;
                match Self::info(ctx, cid)? {
                    Some(info) => {
                        let mut out = vec![1];
                        out.extend_from_slice(&info.encode());
                        out
                    }
                    None => vec![0],
                }
            }
            method::BY_OWNER => {
                let (who, start, count) = (args.address()?, args.number()?, args.number()?);
                args.end()?;
                let (total, cids) = Self::by_owner(ctx, who, start, count)?;
                let mut w = Writer::new().number(total);
                for cid in &cids {
                    w = w.bytes(cid);
                }
                w.finish()
            }
            _ => return Err(Error::BadInput),
        };
        Ok(out)
    }
}

fn read_count(ctx: &Context, who: &Address) -> Result<u64> {
    match ctx.get(&[OWNER_COUNT, &who.0])? {
        Some(bytes) => bytes
            .try_into()
            .map(u64::from_be_bytes)
            .map_err(|_| Error::CorruptStorage),
        None => Ok(0),
    }
}
