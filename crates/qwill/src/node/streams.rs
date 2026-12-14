//! Streams on the node: names, profiles and posts for the front end.
//!
//! ```text
//!   GET  /api/streams/feed     ?before=ID&limit=N         newest posts first
//!   GET  /api/streams/post     ?id=N                      one post, its parent and its replies
//!   GET  /api/streams/profile  ?who=@name|name|0x…&before=N  a profile and its posts
//!   GET  /api/streams/name     ?name=…                    who has it, or what it would cost
//!   POST /api/streams/quote    ?from=0x…|name             (body: action and fields) exact gas, and the call
//!   POST /api/streams/send     ?from=name                 the same, signed by the node (local devnets only)
//!
//!   actions:  name     name=
//!             profile  display=, bio=, link=, avatar=
//!             post     text=, reply_to=, media=
//!             like / unlike   id=
//! ```
//!
//! Dev notes:
//! - Everything is read from the Streams contract with dry runs; the node keeps
//!   no index of its own, so what you see is exactly what the chain holds.
//! - The feed walks post ids down from the newest: ids are dense (1, 2, 3...),
//!   so "the 20 before id N" is just N-1 down to N-20.
//! - A quote returns the call bytes, the gas and the most it can cost, the
//!   same shape as a space's quote, so Qwill Wallet signs both the
//!   same way (`wallet.call`, which checks the bytes against its own).
//! - Names shown everywhere else (the explorer's `party`) come from
//!   `chain_name`, which reads the same contract.

use super::actions::{account, need, Reply};
use super::http::Request;
use super::json::{array, Obj};
use super::spaces::{friendly, person, queue, who_is_calling, Plan};
use super::state::Node;
use qwill_chain::{streams_address, FEE_BASE, FEE_PER_GAS, MAX_TX_GAS};
use qwill_contracts::{
    stream_method as method, Address, Reader, Streams, Writer, MAX_BIO, MAX_DISPLAY, MAX_LINK,
    MAX_MEDIA, MAX_POST,
};

const FEED_DEFAULT: u64 = 20;
const FEED_MAX: u64 = 50;
const REPLIES_SHOWN: u64 = 50;

// ── Reading the contract ───────────────────────────────────────────────────
fn read(node: &Node, input: &[u8]) -> Result<Vec<u8>, String> {
    let chain = node.net.chain();
    chain
        .contracts
        .dry_run(
            streams_address(),
            Address::ZERO,
            chain.next_slot(),
            MAX_TX_GAS,
            input,
        )
        .map_err(|e| e.to_string())?
        .result
        .map_err(|e| friendly(&e.to_string()))
}

/// An account's name on the chain, if it took one.
pub fn chain_name(node: &Node, who: Address) -> Option<String> {
    let bytes = read(
        node,
        &Writer::new().byte(method::NAME_OF).address(who).finish(),
    )
    .ok()?;
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// Who holds a name on the chain.
pub fn owner_of(node: &Node, name: &str) -> Option<Address> {
    let out = read(
        node,
        &Writer::new()
            .byte(method::OWNER_OF)
            .bytes(name.as_bytes())
            .finish(),
    )
    .ok()?;
    match out.split_first() {
        Some((1, rest)) => Address::from_slice(rest),
        _ => None,
    }
}

/// `@mina`, `mina` (a chain name, then a devnet name) or `0x…`.
fn who(node: &Node, text: &str) -> Result<Address, String> {
    let text = text.trim();
    let bare = text.strip_prefix('@').unwrap_or(text).to_ascii_lowercase();
    if let Some(address) = owner_of(node, &bare) {
        return Ok(address);
    }
    account(node, text.strip_prefix('@').unwrap_or(text))
}

fn profile_json(node: &Node, address: Address) -> Result<String, String> {
    let out = read(
        node,
        &Writer::new()
            .byte(method::PROFILE)
            .address(address)
            .finish(),
    )?;
    let mut r = Reader::new(&out);
    let mut text = || {
        r.bytes()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .map_err(|e| e.to_string())
    };
    let (display, bio, link, avatar) = (text()?, text()?, text()?, text()?);
    let mut obj = Obj::new()
        .raw("account", &node.party(address))
        .str("display", &display)
        .str("bio", &bio)
        .str("link", &link)
        .str("avatar", &avatar);
    if let Some(name) = chain_name(node, address) {
        obj = obj.str("handle", &name);
    }
    Ok(obj.finish())
}

/// One post as JSON, with its author's handle and display name.
fn post_json(node: &Node, id: u64) -> Result<String, String> {
    post_and_parent(node, id).map(|(json, _)| json)
}

/// A post as JSON, and the post it replies to (0 for none).
fn post_and_parent(node: &Node, id: u64) -> Result<(String, u64), String> {
    let out = read(
        node,
        &Writer::new().byte(method::GET_POST).number(id).finish(),
    )?;
    let mut r = Reader::new(&out);
    let bad = |e: qwill_contracts::Error| e.to_string();
    let author = r.address().map_err(bad)?;
    let (slot, reply_to, likes, replies) = (
        r.number().map_err(bad)?,
        r.number().map_err(bad)?,
        r.number().map_err(bad)?,
        r.number().map_err(bad)?,
    );
    let text = String::from_utf8_lossy(r.bytes().map_err(bad)?).into_owned();
    let media = String::from_utf8_lossy(r.bytes().map_err(bad)?).into_owned();
    // The author's display name and picture (fields 1 and 4 of a profile).
    let (display, avatar) = read(
        node,
        &Writer::new().byte(method::PROFILE).address(author).finish(),
    )
    .ok()
    .and_then(|out| {
        let mut r = Reader::new(&out);
        let mut next = || {
            r.bytes()
                .ok()
                .map(|b| String::from_utf8_lossy(b).into_owned())
        };
        let display = next()?;
        let (_bio, _link) = (next()?, next()?);
        Some((display, next()?))
    })
    .unwrap_or_default();
    let mut obj = Obj::new()
        .num("id", id)
        .raw("author", &node.party(author))
        .str("display", &display)
        .str("avatar", &avatar)
        .num("slot", slot)
        .num("likes", likes)
        .num("replies", replies)
        .str("text", &text)
        .str("media", &media);
    if reply_to != 0 {
        obj = obj.num("reply_to", reply_to);
    }
    if let Some(name) = chain_name(node, author) {
        obj = obj.str("handle", &name);
    }
    Ok((obj.finish(), reply_to))
}

fn post_count(node: &Node) -> Result<u64, String> {
    let out = read(node, &[method::POST_COUNT])?;
    Reader::new(&out).number().map_err(|e| e.to_string())
}

fn ids(out: &[u8]) -> Result<(u64, Vec<u64>), String> {
    let mut r = Reader::new(out);
    let total = r.number().map_err(|e| e.to_string())?;
    let mut list = Vec::new();
    while let Ok(id) = r.number() {
        list.push(id);
    }
    Ok((total, list))
}

fn limit(request: &Request) -> u64 {
    request
        .param("limit")
        .and_then(|v| v.parse().ok())
        .map_or(FEED_DEFAULT, |n: u64| n.clamp(1, FEED_MAX))
}

// ── The endpoints ───────────────────────────────────────────────────────
pub fn handle(node: &mut Node, request: &Request) -> Option<Reply> {
    Some(match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/api/streams/feed") => feed(node, request),
        ("GET", "/api/streams/post") => one_post(node, request),
        ("GET", "/api/streams/profile") => profile(node, request),
        ("GET", "/api/streams/name") => name(node, request),
        ("POST", "/api/streams/quote") => quote(node, request),
        ("POST", "/api/streams/send") => send(node, request),
        _ => return None,
    })
}

/// The reads a space may make (`/spaces/<id>/api/streams/<lookup>`).
pub fn read_only(node: &Node, lookup: &str, request: &Request) -> Option<Reply> {
    Some(match lookup {
        "feed" => feed(node, request),
        "post" => one_post(node, request),
        "profile" => profile(node, request),
        "name" => name(node, request),
        _ => return None,
    })
}

fn feed(node: &Node, request: &Request) -> Reply {
    let count = post_count(node)?;
    let before = match request.param("before") {
        Some(v) => v
            .parse::<u64>()
            .map_err(|_| "`before` is a post number".to_string())?,
        None => count + 1,
    };
    let top = before.saturating_sub(1).min(count);
    let want = limit(request);
    let shown: Vec<String> = (1..=top)
        .rev()
        .take(want as usize)
        .filter_map(|id| post_json(node, id).ok())
        .collect();
    let oldest = top.saturating_sub(want).saturating_add(1);
    Ok(Obj::new()
        .flag("ok", true)
        .num("count", count)
        .flag("more", oldest > 1 && top > 0)
        .raw("posts", &array(shown))
        .finish())
}

fn one_post(node: &Node, request: &Request) -> Reply {
    let id: u64 = need(request, "id")?
        .parse()
        .map_err(|_| "a post number is a whole number".to_string())?;
    let (post, reply_to) = post_and_parent(node, id)?;
    let out = read(
        node,
        &Writer::new()
            .byte(method::REPLIES)
            .number(id)
            .number(0)
            .number(REPLIES_SHOWN)
            .finish(),
    )?;
    let (total, reply_ids) = ids(&out)?;
    let replies: Vec<String> = reply_ids
        .into_iter()
        .filter_map(|r| post_json(node, r).ok())
        .collect();
    let mut obj = Obj::new()
        .flag("ok", true)
        .raw("post", &post)
        .num("reply_count", total)
        .raw("replies", &array(replies));
    if reply_to != 0 {
        if let Ok(parent) = post_json(node, reply_to) {
            obj = obj.raw("parent", &parent);
        }
    }
    Ok(obj.finish())
}

fn profile(node: &Node, request: &Request) -> Reply {
    let address = who(node, need(request, "who")?)?;
    let start = request
        .param("start")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0u64);
    let out = read(
        node,
        &Writer::new()
            .byte(method::AUTHOR_POSTS)
            .address(address)
            .number(start)
            .number(limit(request))
            .finish(),
    )?;
    let (total, post_ids) = ids(&out)?;
    let posts: Vec<String> = post_ids
        .into_iter()
        .filter_map(|id| post_json(node, id).ok())
        .collect();
    Ok(Obj::new()
        .flag("ok", true)
        .raw("profile", &profile_json(node, address)?)
        .num("post_count", total)
        .raw("posts", &array(posts))
        .finish())
}

fn name(node: &Node, request: &Request) -> Reply {
    let wanted = need(request, "name")?
        .trim()
        .trim_start_matches('@')
        .to_string();
    let mut obj = Obj::new().flag("ok", true).str("name", &wanted);
    if let Some(owner) = owner_of(node, &wanted) {
        obj = obj.flag("taken", true).raw("owner", &node.party(owner));
    } else {
        let gas = Streams::name_gas(wanted.len());
        obj = obj
            .flag("taken", false)
            .num("name_gas", gas)
            .big("name_fee", FEE_PER_GAS * u128::from(gas) + FEE_BASE);
    }
    Ok(obj.finish())
}

/// The call an action asks for, from the form fields in the body.
fn call_input(request: &Request) -> Result<(Vec<u8>, usize, String), String> {
    let field = |key: &str| request.field(key).unwrap_or_default();
    let action = request
        .field("action")
        .ok_or("say what to do: action=name, profile, post, like or unlike")?;
    let limit = |text: &str, max: usize, what: &str| -> Result<(), String> {
        if text.len() > max {
            Err(format!("{what} is at most {max} bytes"))
        } else {
            Ok(())
        }
    };
    Ok(match action.as_str() {
        "name" => {
            let name = field("name").trim().trim_start_matches('@').to_string();
            let input = Writer::new()
                .byte(method::CLAIM_NAME)
                .bytes(name.as_bytes())
                .finish();
            (input, name.len(), format!("take the name @{name}"))
        }
        "profile" => {
            let (display, bio, link, avatar) = (
                field("display"),
                field("bio"),
                field("link"),
                field("avatar"),
            );
            limit(&display, MAX_DISPLAY, "a display name")?;
            limit(&bio, MAX_BIO, "a bio")?;
            limit(&link, MAX_LINK, "a link")?;
            let input = Writer::new()
                .byte(method::SET_PROFILE)
                .bytes(display.as_bytes())
                .bytes(bio.as_bytes())
                .bytes(link.as_bytes())
                .bytes(avatar.as_bytes())
                .finish();
            let bytes = display.len() + bio.len() + link.len() + avatar.len();
            (input, bytes, "update the profile".to_string())
        }
        "post" => {
            let text = field("text");
            let media = field("media");
            limit(&text, MAX_POST, "a post")?;
            limit(&media, MAX_MEDIA, "media")?;
            if text.trim().is_empty() && media.is_empty() {
                return Err("write something first".to_string());
            }
            let reply_to: u64 = match request.field("reply_to").filter(|v| !v.is_empty()) {
                Some(v) => v
                    .parse()
                    .map_err(|_| "reply_to is a post number".to_string())?,
                None => 0,
            };
            let input = Writer::new()
                .byte(method::POST)
                .bytes(text.as_bytes())
                .number(reply_to)
                .bytes(media.as_bytes())
                .finish();
            (
                input,
                text.len() + media.len(),
                if reply_to == 0 {
                    "post".to_string()
                } else {
                    format!("reply to post {reply_to}")
                },
            )
        }
        "like" | "unlike" => {
            let id: u64 = field("id")
                .parse()
                .map_err(|_| "id is a post number".to_string())?;
            let which = if action == "like" {
                method::LIKE
            } else {
                method::UNLIKE
            };
            (
                Writer::new().byte(which).number(id).finish(),
                0,
                format!("{action} post {id}"),
            )
        }
        other => return Err(format!("`{other}` is not something Streams does")),
    })
}

fn quote(node: &Node, request: &Request) -> Reply {
    let (_, caller) = who_is_calling(node, request)?;
    let (input, bytes, what) = call_input(request)?;
    let plan = Plan::for_contract(node, streams_address(), caller, input, bytes)?;
    Ok(plan.json(&node.party(caller)).str("what", &what).finish())
}

fn send(node: &mut Node, request: &Request) -> Reply {
    let from = person(node, request)?;
    let caller = node.net.address_of(&from).unwrap_or(Address::ZERO);
    let (input, bytes, what) = call_input(request)?;
    let plan = Plan::for_contract(node, streams_address(), caller, input, bytes)?;
    queue(node, &from, &plan)?;
    Ok(plan
        .json(&node.party(caller))
        .str(
            "message",
            &format!("{from} will {what}; it lands in the next block"),
        )
        .finish())
}
