//! `Streams`: names, profiles and posts, on the chain.
//!
//! | Job                         | Function                          |
//! |-----------------------------|-----------------------------------|
//! | take a name, for good       | [`Streams::claim_name`]           |
//! | write your profile          | [`Streams::set_profile`]          |
//! | post, or reply to a post    | [`Streams::post`]                 |
//! | like, or take a like back   | [`Streams::like`], [`Streams::unlike`] |
//! | read it all                 | `name_of`, `owner_of`, `profile`, `get_post`, ... |
//!
//! Call data (see `abi.rs`; never renumber a method):
//!
//! | Method        | #  | Arguments                                  | Result |
//! |---------------|----|--------------------------------------------|--------|
//! | `DEPLOY`      | 0  |                                            | |
//! | `CLAIM_NAME`  | 1  | name (bytes)                               | |
//! | `SET_PROFILE` | 2  | display, bio, link, avatar (bytes each)    | |
//! | `POST`        | 3  | text, reply_to (number, 0 = none), media (bytes) | the new id (number) |
//! | `LIKE`        | 4  | post (number)                              | |
//! | `UNLIKE`      | 5  | post (number)                              | |
//! | `NAME_OF`     | 8  | who (address)                              | the name (bytes, empty if none) |
//! | `OWNER_OF`    | 9  | name (bytes)                               | 1 byte (1 if taken), then the address |
//! | `PROFILE`     | 10 | who (address)                              | display, bio, link, avatar (bytes each; all empty if none) |
//! | `POST_COUNT`  | 11 |                                            | number |
//! | `GET_POST`    | 12 | id                                         | author, slot, reply_to, likes, replies (numbers after the address), text, media (bytes) |
//! | `AUTHOR_POSTS`| 13 | who (address), start (number), count (number) | how many they have (number), then that many ids, newest first |
//! | `REPLIES`     | 14 | post, start, count (numbers)               | how many (number), then ids, oldest first |
//! | `LIKED`       | 15 | post (number), who (address)               | 1 byte |
//!
//! Dev notes:
//! - **Names are permanent.** One per account, never changed, never given
//!   back, never moved. That is what lets a name stand for a person. So
//!   short names cost more, through gas: a 3-letter name burns
//!   `NAME_GAS[0]`, down to `NAME_GAS_FLOOR` from 6 letters on. The fee
//!   follows from the gas like any call (see `fees.rs`), so there is no
//!   separate price list to keep in step.
//! - Name rules: 3 to 20 bytes of `a-z`, `0-9` and `_`, starting with a
//!   letter. Lowercase only, so `Mina` and `mina` cannot be two people.
//! - **Profiles change freely.** They are stored in 64-byte pieces like a
//!   space's files, and a rewrite pays only for pieces that changed.
//! - **Posts are for good too.** There is no delete: the chain keeps
//!   everything. A front end can choose not to show something; the chain
//!   cannot forget it. Say so before people post.
//! - `media` is up to `MAX_MEDIA` bytes of references (content hashes from
//!   the node's media store), not the pictures themselves: the chain stays
//!   small. A post needs text or media.
//! - Everything here is public. Never post a secret.

use crate::abi::{Reader, Writer};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
use crate::types::{Address, MAX_VALUE_LEN};

// ── Settings ────────────────────────────────────────────────────────────
pub const MIN_NAME_LEN: usize = 3;
pub const MAX_NAME_LEN: usize = 20;
/// Extra gas a name burns, for 3, 4 and 5 letters.
pub const NAME_GAS: [u64; 3] = [500_000, 200_000, 80_000];
/// Extra gas a name of 6 letters or more burns.
pub const NAME_GAS_FLOOR: u64 = 20_000;
pub const MAX_DISPLAY: usize = 48;
pub const MAX_BIO: usize = 280;
pub const MAX_LINK: usize = 120;
pub const MAX_AVATAR: usize = 64;
pub const MAX_POST: usize = 500;
pub const MAX_MEDIA: usize = 256;
/// Most ids one `AUTHOR_POSTS` or `REPLIES` call returns.
pub const MAX_PAGE: u64 = 100;

/// The call-data method numbers (see the table above).
pub mod method {
    pub const DEPLOY: u8 = 0;
    pub const CLAIM_NAME: u8 = 1;
    pub const SET_PROFILE: u8 = 2;
    pub const POST: u8 = 3;
    pub const LIKE: u8 = 4;
    pub const UNLIKE: u8 = 5;
    pub const NAME_OF: u8 = 8;
    pub const OWNER_OF: u8 = 9;
    pub const PROFILE: u8 = 10;
    pub const POST_COUNT: u8 = 11;
    pub const GET_POST: u8 = 12;
    pub const AUTHOR_POSTS: u8 = 13;
    pub const REPLIES: u8 = 14;
    pub const LIKED: u8 = 15;
}

// ── Storage labels ──────────────────────────────────────────────────────
const INIT: &[u8] = b"streams";
const NAME_BY_ADDRESS: &[u8] = b"streams/name/by-address";
const ADDRESS_BY_NAME: &[u8] = b"streams/name/by-name";
const PROFILE_LEN: &[u8] = b"streams/profile/len";
const PROFILE_PIECE: &[u8] = b"streams/profile/piece";
const NEXT: &[u8] = b"streams/next";
const POST_META: &[u8] = b"streams/post/meta";
const POST_PIECE: &[u8] = b"streams/post/piece";
const LIKES: &[u8] = b"streams/post/likes";
const LIKED: &[u8] = b"streams/post/liked";
const REPLY_COUNT: &[u8] = b"streams/post/reply-count";
const REPLY_AT: &[u8] = b"streams/post/reply";
const AUTHOR_COUNT: &[u8] = b"streams/author/count";
const AUTHOR_AT: &[u8] = b"streams/author/post";

/// A profile: what an account says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    pub display: Vec<u8>,
    pub bio: Vec<u8>,
    pub link: Vec<u8>,
    pub avatar: Vec<u8>,
}

/// A post as it is read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Post {
    pub author: Address,
    pub slot: u64,
    /// 0 if it is not a reply.
    pub reply_to: u64,
    pub likes: u64,
    pub replies: u64,
    pub text: Vec<u8>,
    pub media: Vec<u8>,
}

/// What a post's `POST_META` holds: 44 bytes.
struct Meta {
    author: Address,
    slot: u64,
    reply_to: u64,
    text_len: u32,
    media_len: u32,
}

impl Meta {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(44);
        out.extend_from_slice(&self.author.0);
        out.extend_from_slice(&self.slot.to_be_bytes());
        out.extend_from_slice(&self.reply_to.to_be_bytes());
        out.extend_from_slice(&self.text_len.to_be_bytes());
        out.extend_from_slice(&self.media_len.to_be_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 44 {
            return Err(Error::CorruptStorage);
        }
        let n8 = |at: usize| {
            bytes[at..at + 8]
                .try_into()
                .map(u64::from_be_bytes)
                .map_err(|_| Error::CorruptStorage)
        };
        let n4 = |at: usize| {
            bytes[at..at + 4]
                .try_into()
                .map(u32::from_be_bytes)
                .map_err(|_| Error::CorruptStorage)
        };
        Ok(Self {
            author: Address::from_slice(&bytes[..20]).ok_or(Error::CorruptStorage)?,
            slot: n8(20)?,
            reply_to: n8(28)?,
            text_len: n4(36)?,
            media_len: n4(40)?,
        })
    }
}

pub struct Streams;

impl Streams {
    pub fn deploy(ctx: &mut Context) -> Result<()> {
        ctx.init_once(INIT)
    }

    // ── Names ───────────────────────────────────────────────────────────
    /// The extra gas a name of this length burns.
    pub fn name_gas(len: usize) -> u64 {
        match len {
            0..=2 => NAME_GAS[0],
            3 => NAME_GAS[0],
            4 => NAME_GAS[1],
            5 => NAME_GAS[2],
            _ => NAME_GAS_FLOOR,
        }
    }

    pub fn claim_name(ctx: &mut Context, name: &[u8]) -> Result<()> {
        check_name(name)?;
        let who = ctx.caller();
        if ctx.get(&[NAME_BY_ADDRESS, &who.0])?.is_some() {
            return Err(Error::AlreadyNamed);
        }
        if ctx.get(&[ADDRESS_BY_NAME, name])?.is_some() {
            return Err(Error::NameTaken);
        }
        ctx.consume_gas(Self::name_gas(name.len()))?;
        ctx.set(&[NAME_BY_ADDRESS, &who.0], name)?;
        ctx.set(&[ADDRESS_BY_NAME, name], &who.0)?;
        ctx.emit(Event::NameClaimed { owner: who })
    }

    pub fn name_of(ctx: &Context, who: Address) -> Result<Option<Vec<u8>>> {
        ctx.get(&[NAME_BY_ADDRESS, &who.0])
    }

    pub fn owner_of(ctx: &Context, name: &[u8]) -> Result<Option<Address>> {
        match ctx.get(&[ADDRESS_BY_NAME, name])? {
            Some(bytes) => Address::from_slice(&bytes)
                .map(Some)
                .ok_or(Error::CorruptStorage),
            None => Ok(None),
        }
    }

    // ── Profiles ────────────────────────────────────────────────────────
    pub fn set_profile(ctx: &mut Context, profile: &Profile) -> Result<()> {
        for (field, max) in [
            (&profile.display, MAX_DISPLAY),
            (&profile.bio, MAX_BIO),
            (&profile.link, MAX_LINK),
            (&profile.avatar, MAX_AVATAR),
        ] {
            if field.len() > max || std::str::from_utf8(field).is_err() {
                return Err(Error::BadInput);
            }
        }
        let who = ctx.caller();
        let blob = Writer::new()
            .bytes(&profile.display)
            .bytes(&profile.bio)
            .bytes(&profile.link)
            .bytes(&profile.avatar)
            .finish();
        let old = blob_len(ctx, &[PROFILE_LEN, &who.0])?;
        let piece = |i: u32| crate::key::key(&[PROFILE_PIECE, &who.0, &i.to_be_bytes()]);
        write_pieces(ctx, &piece, &blob, old)?;
        ctx.set_u128(&[PROFILE_LEN, &who.0], blob.len() as u128)
    }

    pub fn profile(ctx: &Context, who: Address) -> Result<Profile> {
        let len = blob_len(ctx, &[PROFILE_LEN, &who.0])?;
        if len == 0 {
            return Ok(Profile::default());
        }
        let piece = |i: u32| crate::key::key(&[PROFILE_PIECE, &who.0, &i.to_be_bytes()]);
        let blob = read_pieces(ctx, &piece, len)?;
        let mut r = Reader::new(&blob);
        let profile = Profile {
            display: r.bytes()?.to_vec(),
            bio: r.bytes()?.to_vec(),
            link: r.bytes()?.to_vec(),
            avatar: r.bytes()?.to_vec(),
        };
        r.end().map_err(|_| Error::CorruptStorage)?;
        Ok(profile)
    }

    // ── Posts ───────────────────────────────────────────────────────────
    pub fn post(ctx: &mut Context, text: &[u8], reply_to: u64, media: &[u8]) -> Result<u64> {
        if text.len() > MAX_POST || media.len() > MAX_MEDIA || (text.is_empty() && media.is_empty())
        {
            return Err(Error::BadInput);
        }
        if std::str::from_utf8(text).is_err() {
            return Err(Error::BadInput);
        }
        if reply_to != 0 {
            load(ctx, reply_to)?;
        }
        let id = Self::post_count(ctx)?
            .checked_add(1)
            .ok_or(Error::Overflow)?;
        ctx.set_u128(&[NEXT], u128::from(id))?;
        let author = ctx.caller();
        let meta = Meta {
            author,
            slot: ctx.slot(),
            reply_to,
            text_len: text.len() as u32,
            media_len: media.len() as u32,
        };
        let key = id.to_be_bytes();
        ctx.set(&[POST_META, &key], &meta.encode())?;
        let body = [text, media].concat();
        let piece = |i: u32| crate::key::key(&[POST_PIECE, &key, &i.to_be_bytes()]);
        write_pieces(ctx, &piece, &body, 0)?;
        // The author's own list, newest last.
        let n = counter(ctx, &[AUTHOR_COUNT, &author.0])?;
        ctx.set(&[AUTHOR_AT, &author.0, &n.to_be_bytes()], &key)?;
        ctx.set_u128(&[AUTHOR_COUNT, &author.0], u128::from(n + 1))?;
        if reply_to != 0 {
            let parent = reply_to.to_be_bytes();
            let n = counter(ctx, &[REPLY_COUNT, &parent])?;
            ctx.set(&[REPLY_AT, &parent, &n.to_be_bytes()], &key)?;
            ctx.set_u128(&[REPLY_COUNT, &parent], u128::from(n + 1))?;
        }
        ctx.emit(Event::Posted {
            id,
            author,
            reply_to,
        })?;
        Ok(id)
    }

    pub fn like(ctx: &mut Context, id: u64) -> Result<()> {
        load(ctx, id)?;
        let key = id.to_be_bytes();
        let who = ctx.caller();
        if ctx.get(&[LIKED, &key, &who.0])?.is_some() {
            return Ok(()); // already: nothing to do, nothing to charge twice
        }
        ctx.set(&[LIKED, &key, &who.0], &[1])?;
        let n = counter(ctx, &[LIKES, &key])?;
        ctx.set_u128(&[LIKES, &key], u128::from(n + 1))
    }

    pub fn unlike(ctx: &mut Context, id: u64) -> Result<()> {
        load(ctx, id)?;
        let key = id.to_be_bytes();
        let who = ctx.caller();
        if ctx.get(&[LIKED, &key, &who.0])?.is_none() {
            return Ok(());
        }
        ctx.delete(&[LIKED, &key, &who.0])?;
        let n = counter(ctx, &[LIKES, &key])?;
        ctx.set_u128(&[LIKES, &key], u128::from(n.saturating_sub(1)))
    }

    pub fn post_count(ctx: &Context) -> Result<u64> {
        u64::try_from(ctx.get_u128(&[NEXT])?).map_err(|_| Error::CorruptStorage)
    }

    pub fn get_post(ctx: &Context, id: u64) -> Result<Post> {
        let meta = load(ctx, id)?;
        let key = id.to_be_bytes();
        let piece = |i: u32| crate::key::key(&[POST_PIECE, &key, &i.to_be_bytes()]);
        let text_len = meta.text_len as usize;
        let body = read_pieces(ctx, &piece, text_len + meta.media_len as usize)?;
        Ok(Post {
            author: meta.author,
            slot: meta.slot,
            reply_to: meta.reply_to,
            likes: counter(ctx, &[LIKES, &key])?,
            replies: counter(ctx, &[REPLY_COUNT, &key])?,
            text: body[..text_len].to_vec(),
            media: body[text_len..].to_vec(),
        })
    }

    pub fn liked(ctx: &Context, id: u64, who: Address) -> Result<bool> {
        Ok(ctx.get(&[LIKED, &id.to_be_bytes(), &who.0])?.is_some())
    }

    /// `(how many they have, ids)`: up to `count` ids, newest first,
    /// skipping the `start` newest.
    pub fn author_posts(
        ctx: &Context,
        who: Address,
        start: u64,
        count: u64,
    ) -> Result<(u64, Vec<u64>)> {
        let total = counter(ctx, &[AUTHOR_COUNT, &who.0])?;
        let mut ids = Vec::new();
        let end = total.saturating_sub(start);
        let begin = end.saturating_sub(count.min(MAX_PAGE));
        for n in (begin..end).rev() {
            ids.push(read_id(ctx, &[AUTHOR_AT, &who.0, &n.to_be_bytes()])?);
        }
        Ok((total, ids))
    }

    /// `(how many replies, ids)`: oldest first, from `start`.
    pub fn replies(ctx: &Context, id: u64, start: u64, count: u64) -> Result<(u64, Vec<u64>)> {
        let key = id.to_be_bytes();
        let total = counter(ctx, &[REPLY_COUNT, &key])?;
        let end = start.saturating_add(count.min(MAX_PAGE)).min(total);
        let mut ids = Vec::new();
        for n in start..end {
            ids.push(read_id(ctx, &[REPLY_AT, &key, &n.to_be_bytes()])?);
        }
        Ok((total, ids))
    }

    // ── Call data in, bytes out ─────────────────────────────────────────
    pub fn dispatch(ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
        let mut args = Reader::new(input);
        let out = match args.byte()? {
            method::DEPLOY => {
                args.end()?;
                Self::deploy(ctx)?;
                Vec::new()
            }
            method::CLAIM_NAME => {
                let name = args.bytes()?;
                args.end()?;
                Self::claim_name(ctx, name)?;
                Vec::new()
            }
            method::SET_PROFILE => {
                let profile = Profile {
                    display: args.bytes()?.to_vec(),
                    bio: args.bytes()?.to_vec(),
                    link: args.bytes()?.to_vec(),
                    avatar: args.bytes()?.to_vec(),
                };
                args.end()?;
                Self::set_profile(ctx, &profile)?;
                Vec::new()
            }
            method::POST => {
                let (text, reply_to, media) = (args.bytes()?, args.number()?, args.bytes()?);
                args.end()?;
                let id = Self::post(ctx, text, reply_to, media)?;
                Writer::new().number(id).finish()
            }
            method::LIKE | method::UNLIKE => {
                let which = input[0];
                let id = args.number()?;
                args.end()?;
                if which == method::LIKE {
                    Self::like(ctx, id)?;
                } else {
                    Self::unlike(ctx, id)?;
                }
                Vec::new()
            }
            method::NAME_OF => {
                let who = args.address()?;
                args.end()?;
                Self::name_of(ctx, who)?.unwrap_or_default()
            }
            method::OWNER_OF => {
                let name = args.bytes()?;
                args.end()?;
                match Self::owner_of(ctx, name)? {
                    Some(who) => Writer::new().byte(1).address(who).finish(),
                    None => vec![0],
                }
            }
            method::PROFILE => {
                let who = args.address()?;
                args.end()?;
                let p = Self::profile(ctx, who)?;
                Writer::new()
                    .bytes(&p.display)
                    .bytes(&p.bio)
                    .bytes(&p.link)
                    .bytes(&p.avatar)
                    .finish()
            }
            method::POST_COUNT => {
                args.end()?;
                Writer::new().number(Self::post_count(ctx)?).finish()
            }
            method::GET_POST => {
                let id = args.number()?;
                args.end()?;
                let p = Self::get_post(ctx, id)?;
                Writer::new()
                    .address(p.author)
                    .number(p.slot)
                    .number(p.reply_to)
                    .number(p.likes)
                    .number(p.replies)
                    .bytes(&p.text)
                    .bytes(&p.media)
                    .finish()
            }
            method::AUTHOR_POSTS | method::REPLIES => {
                let which = input[0];
                let (total, ids) = if which == method::AUTHOR_POSTS {
                    let (who, start, count) = (args.address()?, args.number()?, args.number()?);
                    args.end()?;
                    Self::author_posts(ctx, who, start, count)?
                } else {
                    let (id, start, count) = (args.number()?, args.number()?, args.number()?);
                    args.end()?;
                    Self::replies(ctx, id, start, count)?
                };
                let mut w = Writer::new().number(total);
                for id in ids {
                    w = w.number(id);
                }
                w.finish()
            }
            method::LIKED => {
                let (id, who) = (args.number()?, args.address()?);
                args.end()?;
                vec![u8::from(Self::liked(ctx, id, who)?)]
            }
            _ => return Err(Error::BadInput),
        };
        Ok(out)
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────
fn check_name(name: &[u8]) -> Result<()> {
    let ok = (MIN_NAME_LEN..=MAX_NAME_LEN).contains(&name.len())
        && name[0].is_ascii_lowercase()
        && name
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_');
    if ok {
        Ok(())
    } else {
        Err(Error::BadInput)
    }
}

fn load(ctx: &Context, id: u64) -> Result<Meta> {
    match ctx.get(&[POST_META, &id.to_be_bytes()])? {
        Some(bytes) => Meta::decode(&bytes),
        None => Err(Error::NoSuchPost),
    }
}

fn counter(ctx: &Context, parts: &[&[u8]]) -> Result<u64> {
    u64::try_from(ctx.get_u128(parts)?).map_err(|_| Error::CorruptStorage)
}

fn blob_len(ctx: &Context, parts: &[&[u8]]) -> Result<usize> {
    usize::try_from(ctx.get_u128(parts)?).map_err(|_| Error::CorruptStorage)
}

fn read_id(ctx: &Context, parts: &[&[u8]]) -> Result<u64> {
    let bytes = ctx.get(parts)?.ok_or(Error::CorruptStorage)?;
    bytes
        .try_into()
        .map(u64::from_be_bytes)
        .map_err(|_| Error::CorruptStorage)
}

fn pieces(len: usize) -> u32 {
    u32::try_from(len.div_ceil(MAX_VALUE_LEN)).unwrap_or(u32::MAX)
}

/// Writes `data` in 64-byte pieces, skipping pieces that are already right
/// and deleting pieces past the new end (`old` is the old length).
fn write_pieces(
    ctx: &mut Context,
    key: &dyn Fn(u32) -> Vec<u8>,
    data: &[u8],
    old: usize,
) -> Result<()> {
    let had = pieces(old);
    for (i, chunk) in (0u32..).zip(data.chunks(MAX_VALUE_LEN)) {
        if i < had && ctx.get_raw(&key(i))?.as_deref() == Some(chunk) {
            continue;
        }
        ctx.set_raw(key(i), chunk)?;
    }
    for i in pieces(data.len())..had {
        ctx.delete_raw(key(i))?;
    }
    Ok(())
}

fn read_pieces(ctx: &Context, key: &dyn Fn(u32) -> Vec<u8>, len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    for i in 0..pieces(len) {
        out.extend_from_slice(&ctx.get_raw(&key(i))?.ok_or(Error::CorruptStorage)?);
    }
    if out.len() != len {
        return Err(Error::CorruptStorage);
    }
    Ok(out)
}
