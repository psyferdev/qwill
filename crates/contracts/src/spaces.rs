//! `Spaces`: small websites that live on the chain.
//!
//! A *space* is one page made of three files: an HTML file, a JavaScript file
//! and a CSS file. Anyone can create one. The node then serves it at
//! `/spaces/<id>/` and gives it a read-only API for chain data (see
//! `qwill/src/node/spaces.rs`). This contract is only the storage and the rules.
//!
//! | Job                    | Function                          |
//! |------------------------|-----------------------------------|
//! | make a space           | [`Spaces::create`]                |
//! | change your space      | [`Spaces::update`] (owner only)   |
//! | save a value for a page| [`Spaces::set`] (your own shelf)  |
//! | read it all back       | `count`, `info`, `read_file`, `get` |
//!
//! Call data layouts (see `abi.rs` for the types; never renumber a method):
//!
//! | Method   | # | Arguments                            | Result                                   |
//! |----------|---|--------------------------------------|------------------------------------------|
//! | `DEPLOY` | 0 |                                      |                                          |
//! | `CREATE` | 1 | name, html, js, css (all bytes)      | the new id (number)                      |
//! | `UPDATE` | 2 | id, name, html, js, css              |                                          |
//! | `SET`    | 3 | id, key (bytes), value (bytes)       |                                          |
//! | `COUNT`  | 8 |                                      | how many spaces exist (number)           |
//! | `INFO`   | 9 | id                                   | owner, created, updated, html, js, css (numbers), name (bytes) |
//! | `FILE`   | 10| id, file (byte: 0 html, 1 js, 2 css) | the whole file, as is                    |
//! | `GET`    | 11| id, who (address), key (bytes)       | one byte (1 if set), then the value      |
//!
//! Dev notes:
//! - **Storage is the price.** Files are cut into pieces of `MAX_VALUE_LEN`
//!   (64) bytes and each piece is one write, and the engine charges every
//!   write by its size (`gas.rs`). So a space costs about 4.5 gas per byte, and
//!   the fee follows from the gas. 10 KB of page is about 45,000 gas. That is
//!   the whole pricing rule; there is no separate "space fee" to tune.
//! - **Limits are small on purpose.** Name 32 bytes, all three files together
//!   `MAX_SPACE_BYTES` (128 KiB, which is about 590,000 gas, inside the
//!   1,000,000 a transaction may spend), a key 32 bytes, a value 64 bytes.
//! - **Updates only pay for what changed.** `update` reads each old piece and
//!   skips the write when it is the same, and deletes pieces past the new end,
//!   so editing one line of a big page is cheap and shrinking a page frees state.
//! - **Shelves.** `set` writes to the *caller's own* shelf in a space: the key is
//!   `(space, caller, key)`. Nobody can overwrite anybody else, and a page
//!   reads any account's shelf with `get`. For data the whole page shares, the
//!   owner uses their own shelf and the page reads the owner's. An empty value
//!   deletes the key (the "zero is never stored" rule again).
//! - **Everything here is public.** Chain state is readable by anyone. Never
//!   put a secret in a space or a shelf.
//! - **Ids start at 1** and only go up. Nothing deletes a space.
//! - **Not built:** deleting or transferring a space, per-space fees, a shared
//!   shelf with rules (that would be a contract of its own).

use crate::abi::{Reader, Writer};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
use crate::types::{Address, MAX_VALUE_LEN};

// ── Settings ────────────────────────────────────────────────────────────
/// Longest space name, in bytes.
pub const MAX_NAME_LEN: usize = 32;
/// All three files together.
pub const MAX_SPACE_BYTES: usize = 128 * 1024;
/// Longest shelf key, in bytes.
pub const MAX_KEY_LEN: usize = 32;
/// The size of one stored piece of a file.
pub const CHUNK: usize = MAX_VALUE_LEN;

/// Which file. These numbers are part of the call data.
pub mod file {
    pub const HTML: u8 = 0;
    pub const JS: u8 = 1;
    pub const CSS: u8 = 2;
    /// How many files a space has.
    pub const COUNT: usize = 3;
}

/// The call-data method numbers (see the table above).
pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const CREATE: u8 = 1;
    pub const UPDATE: u8 = 2;
    pub const SET: u8 = 3;
    pub const COUNT: u8 = 8;
    pub const INFO: u8 = 9;
    pub const FILE: u8 = 10;
    pub const GET: u8 = 11;
}

// ── Storage labels (each starts its own part of the key) ────────────────
const INIT: &[u8] = b"spaces";
const NEXT: &[u8] = b"spaces/next";
const META: &[u8] = b"spaces/meta";
const NAMES: &[u8] = b"spaces/name";
const PIECES: &[u8] = b"spaces/piece";
const SHELF: &[u8] = b"spaces/shelf";

/// The three files of a space: html, js, css.
pub type Files<'a> = [&'a [u8]; file::COUNT];

/// What `info` tells about a space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceInfo {
    pub owner: Address,
    /// The slot it was created in.
    pub created: u64,
    /// The slot it last changed in (the same as `created` until an update).
    pub updated: u64,
    /// Bytes in html, js and css.
    pub sizes: [u32; file::COUNT],
    pub name: Vec<u8>,
}

/// What is stored under a space's `META` key: 48 bytes.
struct Meta {
    owner: Address,
    created: u64,
    updated: u64,
    sizes: [u32; file::COUNT],
}

impl Meta {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(48);
        out.extend_from_slice(&self.owner.0);
        out.extend_from_slice(&self.created.to_be_bytes());
        out.extend_from_slice(&self.updated.to_be_bytes());
        for size in self.sizes {
            out.extend_from_slice(&size.to_be_bytes());
        }
        out
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 48 {
            return Err(Error::CorruptStorage);
        }
        let number = |from: usize| -> Result<u64> {
            let part = bytes[from..from + 8].try_into();
            part.map(u64::from_be_bytes)
                .map_err(|_| Error::CorruptStorage)
        };
        let size = |from: usize| -> Result<u32> {
            let part = bytes[from..from + 4].try_into();
            part.map(u32::from_be_bytes)
                .map_err(|_| Error::CorruptStorage)
        };
        Ok(Self {
            owner: Address::from_slice(&bytes[..20]).ok_or(Error::CorruptStorage)?,
            created: number(20)?,
            updated: number(28)?,
            sizes: [size(36)?, size(40)?, size(44)?],
        })
    }
}

pub struct Spaces;

impl Spaces {
    /// The constructor. Run once, as the deploying call.
    pub fn deploy(ctx: &mut Context) -> Result<()> {
        ctx.init_once(INIT)
    }

    // ── Everyone ────────────────────────────────────────────────────────
    /// Makes a space owned by the caller and returns its id.
    pub fn create(ctx: &mut Context, name: &[u8], files: Files<'_>) -> Result<u64> {
        check_name(name)?;
        check_files(&files)?;
        let id = u64::try_from(ctx.get_u128(&[NEXT])?)
            .map_err(|_| Error::Overflow)?
            .checked_add(1)
            .ok_or(Error::Overflow)?;
        ctx.set_u128(&[NEXT], u128::from(id))?;

        let sizes = sizes_of(&files)?;
        let meta = Meta {
            owner: ctx.caller(),
            created: ctx.slot(),
            updated: ctx.slot(),
            sizes,
        };
        let key = id.to_be_bytes();
        ctx.set(&[META, &key], &meta.encode())?;
        ctx.set(&[NAMES, &key], name)?;
        for (which, data) in (0u8..).zip(files) {
            write_file(ctx, id, which, data, 0)?;
        }
        ctx.emit(Event::SpaceCreated {
            id,
            owner: meta.owner,
        })?;
        Ok(id)
    }

    /// Replaces a space's name and files. Only its owner may.
    pub fn update(ctx: &mut Context, id: u64, name: &[u8], files: Files<'_>) -> Result<()> {
        check_name(name)?;
        check_files(&files)?;
        let old = load(ctx, id)?;
        if old.owner != ctx.caller() {
            return Err(Error::NotOwner {
                caller: ctx.caller(),
            });
        }
        for (which, data) in (0u8..).zip(files) {
            write_file(ctx, id, which, data, old.sizes[usize::from(which)] as usize)?;
        }
        let key = id.to_be_bytes();
        let meta = Meta {
            updated: ctx.slot(),
            sizes: sizes_of(&files)?,
            ..old
        };
        ctx.set(&[META, &key], &meta.encode())?;
        ctx.set(&[NAMES, &key], name)
    }

    /// Saves `value` under `key` on the caller's own shelf in space `id`. An
    /// empty value deletes the key.
    pub fn set(ctx: &mut Context, id: u64, key: &[u8], value: &[u8]) -> Result<()> {
        load(ctx, id)?;
        check_key(key)?;
        let id = id.to_be_bytes();
        let who = ctx.caller().0;
        if value.is_empty() {
            ctx.delete(&[SHELF, &id, &who, key])
        } else {
            ctx.set(&[SHELF, &id, &who, key], value)
        }
    }

    // ── Reading ─────────────────────────────────────────────────────────
    /// How many spaces have been made.
    pub fn count(ctx: &Context) -> Result<u64> {
        u64::try_from(ctx.get_u128(&[NEXT])?).map_err(|_| Error::CorruptStorage)
    }

    pub fn info(ctx: &Context, id: u64) -> Result<SpaceInfo> {
        let meta = load(ctx, id)?;
        let name = ctx
            .get(&[NAMES, &id.to_be_bytes()])?
            .ok_or(Error::CorruptStorage)?;
        Ok(SpaceInfo {
            owner: meta.owner,
            created: meta.created,
            updated: meta.updated,
            sizes: meta.sizes,
            name,
        })
    }

    /// One whole file. `which` is `file::HTML`, `file::JS` or `file::CSS`.
    pub fn read_file(ctx: &Context, id: u64, which: u8) -> Result<Vec<u8>> {
        let meta = load(ctx, id)?;
        let size = *meta.sizes.get(usize::from(which)).ok_or(Error::BadInput)? as usize;
        let mut out = Vec::with_capacity(size);
        for index in 0..pieces(size) {
            let piece = ctx
                .get_raw(&piece_key(id, which, index))?
                .ok_or(Error::CorruptStorage)?;
            out.extend_from_slice(&piece);
        }
        if out.len() != size {
            return Err(Error::CorruptStorage);
        }
        Ok(out)
    }

    /// What `who` saved under `key`, if anything.
    pub fn get(ctx: &Context, id: u64, who: Address, key: &[u8]) -> Result<Option<Vec<u8>>> {
        load(ctx, id)?;
        check_key(key)?;
        ctx.get(&[SHELF, &id.to_be_bytes(), &who.0, key])
    }

    // ── Call data in, bytes out ─────────────────────────────────────────
    /// Runs one call given as bytes: `[method][arguments...]`. The same entry
    /// point a VM contract exports (see `ManagedToken::dispatch`).
    pub fn dispatch(ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
        let mut args = Reader::new(input);
        Ok(match args.byte()? {
            method::DEPLOY => {
                args.end()?;
                Self::deploy(ctx)?;
                Vec::new()
            }
            method::CREATE => {
                let name = args.bytes()?;
                let files = [args.bytes()?, args.bytes()?, args.bytes()?];
                args.end()?;
                let id = Self::create(ctx, name, files)?;
                Writer::new().number(id).finish()
            }
            method::UPDATE => {
                let id = args.number()?;
                let name = args.bytes()?;
                let files = [args.bytes()?, args.bytes()?, args.bytes()?];
                args.end()?;
                Self::update(ctx, id, name, files)?;
                Vec::new()
            }
            method::SET => {
                let (id, key, value) = (args.number()?, args.bytes()?, args.bytes()?);
                args.end()?;
                Self::set(ctx, id, key, value)?;
                Vec::new()
            }
            method::COUNT => {
                args.end()?;
                Writer::new().number(Self::count(ctx)?).finish()
            }
            method::INFO => {
                let id = args.number()?;
                args.end()?;
                let info = Self::info(ctx, id)?;
                let [html, js, css] = info.sizes.map(u64::from);
                Writer::new()
                    .address(info.owner)
                    .number(info.created)
                    .number(info.updated)
                    .number(html)
                    .number(js)
                    .number(css)
                    .bytes(&info.name)
                    .finish()
            }
            method::FILE => {
                let (id, which) = (args.number()?, args.byte()?);
                args.end()?;
                Self::read_file(ctx, id, which)?
            }
            method::GET => {
                let (id, who, key) = (args.number()?, args.address()?, args.bytes()?);
                args.end()?;
                match Self::get(ctx, id, who, key)? {
                    Some(mut value) => {
                        value.insert(0, 1);
                        value
                    }
                    None => vec![0],
                }
            }
            _ => return Err(Error::BadInput),
        })
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────
fn load(ctx: &Context, id: u64) -> Result<Meta> {
    match ctx.get(&[META, &id.to_be_bytes()])? {
        Some(bytes) => Meta::decode(&bytes),
        None => Err(Error::NoSuchSpace),
    }
}

/// A name is 1 to `MAX_NAME_LEN` bytes of text with no control characters.
fn check_name(name: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(name).map_err(|_| Error::BadInput)?;
    if name.is_empty() || name.len() > MAX_NAME_LEN || text.chars().any(char::is_control) {
        return Err(Error::BadInput);
    }
    Ok(())
}

fn check_key(key: &[u8]) -> Result<()> {
    if key.is_empty() || key.len() > MAX_KEY_LEN {
        return Err(Error::BadInput);
    }
    Ok(())
}

/// The page needs html; the three together must fit.
fn check_files(files: &Files<'_>) -> Result<()> {
    if files[usize::from(file::HTML)].is_empty() {
        return Err(Error::BadInput);
    }
    let total: usize = files.iter().map(|f| f.len()).sum();
    if total > MAX_SPACE_BYTES {
        return Err(Error::SpaceTooLarge);
    }
    Ok(())
}

fn sizes_of(files: &Files<'_>) -> Result<[u32; file::COUNT]> {
    let size = |data: &[u8]| u32::try_from(data.len()).map_err(|_| Error::SpaceTooLarge);
    Ok([size(files[0])?, size(files[1])?, size(files[2])?])
}

/// How many pieces `size` bytes take.
fn pieces(size: usize) -> u32 {
    // At most MAX_SPACE_BYTES / CHUNK, far inside a u32.
    u32::try_from(size.div_ceil(CHUNK)).unwrap_or(u32::MAX)
}

fn piece_key(id: u64, which: u8, index: u32) -> Vec<u8> {
    crate::key::key(&[PIECES, &id.to_be_bytes(), &[which], &index.to_be_bytes()])
}

/// Writes `data` as pieces, skips pieces that are already right, and deletes
/// pieces that are past the new end. `old_size` is 0 for a new space.
fn write_file(ctx: &mut Context, id: u64, which: u8, data: &[u8], old_size: usize) -> Result<()> {
    let old_pieces = pieces(old_size);
    for (index, piece) in (0u32..).zip(data.chunks(CHUNK)) {
        let key = piece_key(id, which, index);
        if index < old_pieces && ctx.get_raw(&key)?.as_deref() == Some(piece) {
            continue;
        }
        ctx.set_raw(key, piece)?;
    }
    for index in pieces(data.len())..old_pieces {
        ctx.delete_raw(piece_key(id, which, index))?;
    }
    Ok(())
}
