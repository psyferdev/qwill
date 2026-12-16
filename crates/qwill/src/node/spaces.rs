//! Spaces on the node: serve each space's page, give it a read-only API, and
//! let the front end create and change spaces.
//!
//! The contract (`qwill_contracts::Spaces`) only stores the files. This file is the
//! web side:
//!
//! ```text
//!   GET  /spaces/<id>/              the page (the space's HTML, with its CSS and JS linked in)
//!   GET  /spaces/<id>/app.js        the space's JavaScript
//!   GET  /spaces/<id>/style.css     the space's CSS
//!   GET  /spaces/<id>/api/info      the space (name, owner, sizes) and the chain head
//!   GET  /spaces/<id>/api/head      the slot and the stats (block time, finality, ...)
//!   GET  /spaces/<id>/api/kv        ?key=&who=   one saved value (who: a name or 0x…, default the owner)
//!   GET  /spaces/<id>/api/explorer/…  the same lookups as the explorer: blocks, block, txs, tx, address, holders
//!
//!   GET  /api/spaces                ?limit=&owner=   the newest spaces, for the front end
//!   GET  /api/space                 ?id=             one space
//!   GET  /api/space/files           ?id=             its three files as text (to edit them)
//!   POST /api/space/quote           ?from=[&id=]     (body: name, html, js, css)  what it would cost
//!   POST /api/space/create          ?from=           (same body)                  queue the transaction
//!   POST /api/space/update          ?from=&id=       (same body)
//!   POST /api/space/set             ?from=&id=&key=&value=[&quote=1]   save a value on your own shelf
//!                                   (`quote=1` only prices it)
//! ```
//!
//! Dev notes: **a space is somebody else's code, run in your browser, on the
//! same address as your wallets.** Everything here is about that.
//! - **The sandbox is a header, not a hope.** A space's page is sent with
//!   `Content-Security-Policy: sandbox allow-scripts …`. That makes the browser
//!   treat it as a stranger: no cookies, no `localStorage` of the app, no reaching
//!   into the page that frames it, and requests it makes carry `Origin: null`.
//!   It applies even if someone opens `/spaces/<id>/` directly in a tab.
//! - **`Origin: null` can only read.** `http.rs` accepts it for `GET /spaces/…` and
//!   refuses it everywhere else, so a space cannot POST to `/api/send` or
//!   anywhere. The policy also limits `connect-src` to `/spaces/<id>/api/` and
//!   forbids other sites and plugins. Two locks on the same door.
//! - **Forms work, but only in script.** `allow-forms` is in the sandbox because
//!   without it Chrome never fires a form's `submit` event, so a page cannot
//!   even handle its own form in JavaScript. `form-action 'none'` still stops a
//!   form from being sent anywhere.
//! - **Writes go through a person.** A page cannot sign anything. To save a value
//!   it asks the front end (`window.qwill.kv.set`, see `spaces-sdk.js`), which
//!   shows who is asking and the cost, and only then sends `POST /api/space/set`
//!   as the visiting account.
//! - **The read API shows only public chain data** (what the explorer shows), so
//!   a space can read a balance but never touch a key. Treat everything it can
//!   read as readable by whoever wrote the page.
//! - **The page is not rewritten.** Only two things are added: a `<link>` to the
//!   CSS and `<script>` tags for the SDK and the JS, unless the HTML already
//!   names `style.css` or `app.js` itself. The SDK goes first so the page's own
//!   script can use `qwill` straight away.
//! - Prices are not set here. The contract charges gas by byte; a quote is a dry run
//!   of the very call that would be sent, so it is exact, not an estimate.

use super::actions::{account, need, sender, Reply};
use super::http::{respond_with, Request, APP_CSP};
use super::json::{array, Obj};
use super::state::Node;
use qwill_chain::{spaces_address, Body, FEE_BASE, FEE_PER_GAS, MAX_TX_GAS};
use qwill_contracts::{
    space_file, space_method as method, Address, Reader, Writer, MAX_SPACE_BYTES,
    MAX_SPACE_KEY_LEN, MAX_SPACE_NAME_LEN, MAX_VALUE_LEN,
};
use std::net::TcpStream;

// ── Settings ────────────────────────────────────────────────────────────
const LIST_DEFAULT: usize = 24;
const LIST_MAX: usize = 100;
/// The most spaces looked at to answer one list request.
const SCAN_MAX: u64 = 1_000;
/// Extra gas asked for over a dry run, so a small difference between the
/// quote and the block (a longer id) cannot make a transaction fail.
pub(super) const GAS_MARGIN_PERCENT: u64 = 20;
pub(super) const GAS_MARGIN_FLAT: u64 = 2_000;

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JSON: &str = "application/json";

/// What a space's page may do. The first word is the sandbox. `base` is how
/// the visitor reached the node (`https://node.example.org` behind a proxy);
/// `framers` are the other sites allowed to show spaces (`--allow-origin`).
fn page_csp(base: &str, id: impl std::fmt::Display, framers: &[String]) -> String {
    let mut ancestors = String::from("'self'");
    for site in framers {
        ancestors.push(' ');
        ancestors.push_str(site);
    }
    // Pictures and video from the chain's media store, or an IPFS gateway.
    let gateway = super::http::access()
        .ipfs_gateway
        .as_ref()
        .map(|g| format!(" {g}"))
        .unwrap_or_default();
    format!(
        "sandbox allow-scripts allow-forms allow-modals; default-src 'none'; \
         script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; \
         img-src data: blob: {base}/media/{gateway}; font-src data: {base}/media/; \
         media-src data: blob: {base}/media/{gateway}; \
         connect-src {base}/spaces/{id}/api/; \
         base-uri 'none'; form-action 'none'; frame-ancestors {ancestors}"
    )
}

// ── Answers for `/spaces/…` ─────────────────────────────────────────────
/// A response built on the node thread, written on the connection thread.
pub struct Served {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    csp: Option<String>,
    headers: Vec<(&'static str, String)>,
}

impl Served {
    fn plain(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type,
            body,
            csp: None,
            headers: Vec::new(),
        }
    }

    fn text(status: u16, message: &str) -> Self {
        Self::plain(status, "text/plain; charset=utf-8", message.into())
    }

    fn json(status: u16, body: &str) -> Self {
        let mut served = Self::plain(status, JSON, body.into());
        // Read-only public data: any page, including a sandboxed one, may read it.
        served
            .headers
            .push(("Access-Control-Allow-Origin", "*".into()));
        served
    }

    pub fn send(&self, stream: &mut TcpStream) -> std::io::Result<()> {
        let extra: Vec<(&str, &str)> = self.headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let csp = self.csp.as_deref().unwrap_or(APP_CSP);
        respond_with(
            stream,
            self.status,
            self.content_type,
            &self.body,
            csp,
            &extra,
        )
    }
}

/// Answers any `GET /spaces/…` request.
pub fn serve(node: &Node, request: &Request) -> Served {
    let Some(rest) = request.path.strip_prefix("/spaces/") else {
        return Served::text(404, "not found");
    };
    if let Some(rest) = rest.strip_prefix("preview/") {
        return serve_preview(node, request, rest);
    }
    let (id_text, tail) = match rest.split_once('/') {
        Some((id, tail)) => (id, Some(tail)),
        None => (rest, None),
    };
    let id = match id_text.parse::<u64>() {
        Ok(id) if id_text.bytes().all(|b| b.is_ascii_digit()) => id,
        _ => return Served::text(404, "not found: a space address looks like /spaces/1/"),
    };
    match tail {
        // The page links to `style.css` and `api/…` relative to its own address,
        // so it must be served from the address with the slash.
        None => {
            let mut served = Served::text(301, "moved");
            served.headers.push(("Location", format!("/spaces/{id}/")));
            served
        }
        Some("") => page(node, request, id),
        Some("app.js") => file(node, id, space_file::JS, JS),
        Some("style.css") => file(node, id, space_file::CSS, CSS),
        Some(api) if api.starts_with("api/") => api_call(node, request, id, &api[4..]),
        Some(_) => Served::text(404, "not found"),
    }
}

fn missing(id: u64) -> Served {
    Served::text(404, &format!("there is no space {id}"))
}

fn page(node: &Node, request: &Request, id: u64) -> Served {
    if info(node, id).is_err() {
        return missing(id);
    }
    match read_file(node, id, space_file::HTML) {
        Ok(html) => sandboxed_page(request, &String::from_utf8_lossy(&html), id),
        Err(why) => Served::text(500, &why),
    }
}

fn file(node: &Node, id: u64, which: u8, content_type: &'static str) -> Served {
    if info(node, id).is_err() {
        return missing(id);
    }
    match read_file(node, id, which) {
        Ok(bytes) => Served::plain(200, content_type, bytes),
        Err(why) => Served::text(500, &why),
    }
}

/// A space's page under its sandbox policy. `at` is what follows
/// `/spaces/` in its address: an id, or `preview/<token>`.
fn sandboxed_page(request: &Request, html: &str, at: impl std::fmt::Display) -> Served {
    let mut served = Served::plain(200, HTML, assemble(html).into_bytes());
    let access = super::http::access();
    let base = access
        .public_url
        .clone()
        .unwrap_or_else(|| format!("http://{}", request.host));
    served.csp = Some(page_csp(&base, at, &access.origins));
    served
}

// ── Previews ────────────────────────────────────────────────────────────
/// A draft shown while it is being written: in memory only, for
/// `PREVIEW_MINUTES`, at most `MAX_PREVIEWS` at a time (the oldest goes).
pub struct Preview {
    /// Who the draft says owns it (the editor's chosen account), so a page
    /// that reads `space.owner` works in the preview too.
    owner: Option<Address>,
    html: String,
    js: String,
    css: String,
    made: std::time::Instant,
}

const MAX_PREVIEWS: usize = 64;
const PREVIEW_MINUTES: u64 = 15;

/// `POST /api/space/preview` (body: html, js, css): keeps a draft and says
/// where to see it. Signs nothing, so a public node allows it.
pub fn preview(node: &mut Node, request: &Request) -> Reply {
    // A public node does not host anonymous pages on its own domain: anyone
    // could put up a phishing page there for free (QW-29). Preview on your
    // own node (`qwill devnet --serve`) instead.
    if super::http::access().public {
        return Err(
            "previews are off on a public node; preview on your own node \
                    (`qwill devnet --serve`), then publish here"
                .into(),
        );
    }
    let html = request.field("html").unwrap_or_default();
    let js = request.field("js").unwrap_or_default();
    let css = request.field("css").unwrap_or_default();
    let owner = match request.param("owner") {
        Some(who) => Some(account(node, who)?),
        None => None,
    };
    if html.len() + js.len() + css.len() > MAX_SPACE_BYTES {
        return Err(format!(
            "a space holds at most {} KB in all",
            MAX_SPACE_BYTES / 1024
        ));
    }
    let previews = &mut node.previews;
    let ttl = std::time::Duration::from_secs(PREVIEW_MINUTES * 60);
    previews.retain(|_, p| p.made.elapsed() < ttl);
    while previews.len() >= MAX_PREVIEWS {
        let oldest = previews
            .iter()
            .min_by_key(|(_, p)| p.made)
            .map(|(t, _)| t.clone());
        match oldest {
            Some(token) => previews.remove(&token),
            None => break,
        };
    }
    let mut raw = [0u8; 12];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut raw);
    let token = to_hex(&raw);
    previews.insert(
        token.clone(),
        Preview {
            owner,
            html,
            js,
            css,
            made: std::time::Instant::now(),
        },
    );
    Ok(Obj::new()
        .flag("ok", true)
        .str("token", &token)
        .str("path", &format!("/spaces/preview/{token}/"))
        .num("minutes", PREVIEW_MINUTES)
        .finish())
}

fn serve_preview(node: &Node, request: &Request, rest: &str) -> Served {
    let (token, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let Some(draft) = node.previews.get(token) else {
        return Served::text(
            404,
            "this preview has expired: edit the space to make a new one",
        );
    };
    let at = format!("preview/{token}");
    match tail {
        "" => sandboxed_page(request, &draft.html, &at),
        "app.js" => Served::plain(200, JS, draft.js.clone().into_bytes()),
        "style.css" => Served::plain(200, CSS, draft.css.clone().into_bytes()),
        api if api.starts_with("api/") => {
            let call = &api[4..];
            let reply = match call {
                "info" => {
                    let mut space = Obj::new().flag("preview", true).str("name", "preview");
                    if let Some(owner) = draft.owner {
                        space = space.raw("owner", &node.party(owner));
                    }
                    Ok(Obj::new()
                        .flag("ok", true)
                        .raw("space", &space.finish())
                        .raw("chain", &chain_json(node))
                        .finish())
                }
                // A draft has no shelf and no contract yet: say so plainly.
                "kv" => Ok(Obj::new()
                    .flag("ok", true)
                    .flag("exists", false)
                    .flag("preview", true)
                    .finish()),
                "contract" => {
                    Err("a preview has no contract; link one to the saved space".to_string())
                }
                other => match common_api(node, request, other) {
                    Some(reply) => reply,
                    None => return Served::json(404, r#"{"ok":false,"error":"no such call"}"#),
                },
            };
            json_reply(reply)
        }
        _ => Served::text(404, "not found"),
    }
}

/// What every space (and every preview) may read: the chain head and stats,
/// the explorer's lookups, and Streams.
fn common_api(node: &Node, request: &Request, call: &str) -> Option<Reply> {
    if call == "head" {
        return Some(Ok(Obj::new()
            .flag("ok", true)
            .raw("chain", &chain_json(node))
            .raw("stats", &node.stats_json())
            .finish()));
    }
    if let Some(lookup) = call.strip_prefix("explorer/") {
        let forwarded = Request {
            path: format!("/api/explorer/{lookup}"),
            ..request.clone()
        };
        return super::explorer::handle(node, &forwarded);
    }
    if let Some(lookup) = call.strip_prefix("streams/") {
        return super::streams::read_only(node, lookup, request);
    }
    if call == "media/info" {
        return Some(super::media::read_info(node, request));
    }
    None
}

fn json_reply(reply: Reply) -> Served {
    match reply {
        Ok(body) => Served::json(200, &body),
        Err(why) => Served::json(
            400,
            &Obj::new().flag("ok", false).str("error", &why).finish(),
        ),
    }
}

/// The page, with the SDK, the CSS and the JS linked in unless it links them.
fn assemble(html: &str) -> String {
    let mut head = String::new();
    if !html.contains("spaces-sdk.js") {
        head.push_str("<script src=\"/spaces-sdk.js\"></script>");
    }
    if !html.contains("style.css") {
        head.push_str("<link rel=\"stylesheet\" href=\"style.css\">");
    }
    let mut tail = String::new();
    if !html.contains("app.js") {
        tail.push_str("<script src=\"app.js\"></script>");
    }
    // ASCII lowercase keeps every byte offset, so positions carry over.
    let lower = html.to_ascii_lowercase();
    let mut page = html.to_string();
    // Back to front, so the first insertion does not move the second.
    match lower.rfind("</body>") {
        Some(at) => page.insert_str(at, &tail),
        None => page.push_str(&tail),
    }
    match lower.find("</head>") {
        Some(at) => page.insert_str(at, &head),
        None => page.insert_str(0, &head),
    }
    page
}

// ── The API a space may call ────────────────────────────────────────────
fn api_call(node: &Node, request: &Request, id: u64, call: &str) -> Served {
    let Ok(about) = info(node, id) else {
        return missing(id);
    };
    let reply = match call {
        "info" => {
            let mut space = info_json(node, id, &about);
            if let Some(contract) = linked_contract(node, id, &about) {
                space = format!(
                    "{},\"contract\":\"{contract}\"}}",
                    &space[..space.len() - 1]
                );
            }
            Ok(Obj::new()
                .flag("ok", true)
                .raw("space", &space)
                .raw("chain", &chain_json(node))
                .finish())
        }
        "kv" => kv(node, request, id, &about),
        "contract" => contract_read(node, request, id, &about),
        other => match common_api(node, request, other) {
            Some(reply) => reply,
            None => return Served::json(404, r#"{"ok":false,"error":"no such call"}"#),
        },
    };
    json_reply(reply)
}

/// The shelf key where a space's owner names its contract.
pub const CONTRACT_KEY: &str = "contract";

/// The contract a space's owner linked (`CONTRACT_KEY` on the owner's shelf), if
/// it is a deployed contract.
fn linked_contract(node: &Node, id: u64, about: &Info) -> Option<Address> {
    let value = shelf_get(node, id, about.owner, CONTRACT_KEY.as_bytes()).ok()??;
    let text = String::from_utf8(value).ok()?;
    let address = super::actions::parse_address(text.trim().strip_prefix("0x")?).ok()?;
    node.net
        .chain()
        .contracts
        .contains(address)
        .then_some(address)
}

/// `GET /spaces/<id>/api/contract?input=<hex>[&as=0x…]`: runs the space's contract
/// without keeping anything (a read), as `as` or as nobody.
fn contract_read(node: &Node, request: &Request, id: u64, about: &Info) -> Reply {
    let contract = linked_contract(node, id, about).ok_or("this space has no contract linked")?;
    let input = request.param("input").unwrap_or("");
    let input = from_hex(input.trim_start_matches("0x")).ok_or("`input` is hex")?;
    let caller = match request.param("as") {
        Some(who) => account(node, who)?,
        None => Address::ZERO,
    };
    let chain = node.net.chain();
    let outcome = chain
        .contracts
        .dry_run(contract, caller, chain.next_slot(), MAX_TX_GAS, &input)
        .map_err(|e| e.to_string())?;
    let mut out = Obj::new()
        .flag("ok", true)
        .str("contract", &contract.to_string())
        .num("gas", outcome.gas_used);
    out = match outcome.result {
        Ok(bytes) => out.flag("success", true).str("output", &to_hex(&bytes)),
        Err(error) => out.flag("success", false).str("error", &error.to_string()),
    };
    Ok(out.finish())
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() || text.len() > 2 * 64 * 1024 {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn chain_json(node: &Node) -> String {
    let chain = node.net.chain();
    Obj::new()
        .str("network", node.net.network().name())
        .num("slot", chain.next_slot())
        .num(
            "validators",
            chain.seats.voting_at(chain.next_slot()) as u64,
        )
        .finish()
}

fn kv(node: &Node, request: &Request, id: u64, about: &Info) -> Reply {
    let key = need(request, "key")?;
    if key.len() > MAX_SPACE_KEY_LEN {
        return Err(format!("a key is at most {MAX_SPACE_KEY_LEN} bytes"));
    }
    let who = match request.param("who") {
        Some(who) => account(node, who)?,
        None => about.owner,
    };
    let value = shelf_get(node, id, who, key.as_bytes())?;
    let mut out = Obj::new()
        .flag("ok", true)
        .str("key", key)
        .raw("who", &node.party(who))
        .flag("exists", value.is_some());
    if let Some(bytes) = value {
        out = out
            .num("bytes", bytes.len() as u64)
            .str("hex", &to_hex(&bytes));
        out = match String::from_utf8(bytes) {
            Ok(text) => out.str("value", &text),
            Err(_) => out.raw("value", "null"),
        };
    }
    Ok(out.finish())
}

// ── What the front end asks ─────────────────────────────────────────────
/// `GET /api/spaces`
pub fn list(node: &Node, request: &Request) -> Reply {
    let limit = request
        .param("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(LIST_DEFAULT, |n| n.clamp(1, LIST_MAX));
    let owner = request
        .param("owner")
        .map(|o| account(node, o))
        .transpose()?;
    let total = count(node)?;
    let mut shown = Vec::new();
    for (scanned, id) in (1..=total).rev().enumerate() {
        if shown.len() >= limit || scanned as u64 >= SCAN_MAX {
            break;
        }
        let about = info(node, id)?;
        if owner.is_none_or(|wanted| wanted == about.owner) {
            shown.push(info_json(node, id, &about));
        }
    }
    Ok(Obj::new()
        .flag("ok", true)
        .num("count", total)
        .raw("limits", &limits_json())
        .raw("spaces", &array(shown))
        .finish())
}

/// `GET /api/space`
pub fn one(node: &Node, request: &Request) -> Reply {
    let id = parse_id(need(request, "id")?)?;
    let about = info(node, id)?;
    Ok(Obj::new()
        .flag("ok", true)
        .raw("space", &info_json(node, id, &about))
        .raw("limits", &limits_json())
        .finish())
}

/// `GET /api/space/files`
pub fn files(node: &Node, request: &Request) -> Reply {
    let id = parse_id(need(request, "id")?)?;
    let about = info(node, id)?;
    let text = |which| {
        read_file(node, id, which).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    };
    Ok(Obj::new()
        .flag("ok", true)
        .str("name", &about.name)
        .raw("owner", &node.party(about.owner))
        .str("html", &text(space_file::HTML)?)
        .str("js", &text(space_file::JS)?)
        .str("css", &text(space_file::CSS)?)
        .finish())
}

/// `POST /api/space/quote`
pub fn quote(node: &Node, request: &Request) -> Reply {
    let (_, caller) = who_is_calling(node, request)?;
    let plan = plan(node, request, caller)?;
    Ok(plan.json(&node.party(caller)).finish())
}

/// `POST /api/space/create`
pub fn create(node: &mut Node, request: &Request) -> Reply {
    let (from, caller) = who_is_calling(node, request)?;
    let from = from.ok_or("missing `from`: who is making the space?")?;
    let plan = plan(node, request, caller)?;
    let next = count(node)? + 1;
    queue(node, &from, &plan)?;
    Ok(plan
        .json(&node.party(caller))
        .num("expected_id", next)
        .str(
            "message",
            &format!("{from} is creating a space; it goes live in the next block"),
        )
        .finish())
}

/// `POST /api/space/update`
pub fn update(node: &mut Node, request: &Request) -> Reply {
    let (from, caller) = who_is_calling(node, request)?;
    let from = from.ok_or("missing `from`: who owns this space?")?;
    let plan = plan(node, request, caller)?;
    queue(node, &from, &plan)?;
    Ok(plan
        .json(&node.party(caller))
        .str(
            "message",
            &format!("{from} is updating the space; the change lands in the next block"),
        )
        .finish())
}

/// `POST /api/space/set`
pub fn set_value(node: &mut Node, request: &Request) -> Reply {
    let quoting = request.param("quote") == Some("1");
    // A quote may come from Qwill Wallet's address; a send needs a name.
    let (from, caller) = if quoting {
        let (name, address) = who_is_calling(node, request)?;
        (name.unwrap_or_default(), address)
    } else {
        let name = person(node, request)?;
        let address = node.net.address_of(&name).unwrap_or(Address::ZERO);
        (name, address)
    };
    let id = parse_id(need(request, "id")?)?;
    let key = need(request, "key")?;
    // An empty value deletes the key, so it may be empty (`param` hides those).
    let value = request
        .query
        .iter()
        .find(|(k, _)| k == "value")
        .map(|(_, v)| v.as_str())
        .ok_or("missing `value` (leave it empty to delete the key)")?;
    if key.len() > MAX_SPACE_KEY_LEN {
        return Err(format!("a key is at most {MAX_SPACE_KEY_LEN} bytes"));
    }
    if value.len() > MAX_VALUE_LEN {
        return Err(format!("a saved value is at most {MAX_VALUE_LEN} bytes"));
    }
    info(node, id)?;
    let input = Writer::new()
        .byte(method::SET)
        .number(id)
        .bytes(key.as_bytes())
        .bytes(value.as_bytes())
        .finish();
    let plan = Plan::new(node, caller, input, key.len() + value.len())?;
    if quoting {
        return Ok(plan.json(&node.party(caller)).finish());
    }
    queue(node, &from, &plan)?;
    Ok(plan
        .json(&node.party(caller))
        .str(
            "message",
            &format!("{from} is saving `{key}` in space {id}"),
        )
        .finish())
}

// ── Planning a transaction ──────────────────────────────────────────────
/// A call to a contract, checked by running it once without keeping anything.
pub(super) struct Plan {
    contract: Address,
    input: Vec<u8>,
    gas_used: u64,
    gas_limit: u64,
    bytes: usize,
}

impl Plan {
    fn new(node: &Node, caller: Address, input: Vec<u8>, bytes: usize) -> Result<Self, String> {
        Self::for_contract(node, spaces_address(), caller, input, bytes)
    }

    /// A call to `contract`, dry-run as `caller`.
    pub(super) fn for_contract(
        node: &Node,
        contract: Address,
        caller: Address,
        input: Vec<u8>,
        bytes: usize,
    ) -> Result<Self, String> {
        let outcome = node
            .net
            .chain()
            .contracts
            .dry_run(contract, caller, next_slot(node), MAX_TX_GAS, &input)
            .map_err(|e| e.to_string())?;
        outcome.result.map_err(|e| friendly(&e.to_string()))?;
        let gas_used = outcome.gas_used;
        let gas_limit =
            (gas_used + gas_used * GAS_MARGIN_PERCENT / 100 + GAS_MARGIN_FLAT).min(MAX_TX_GAS);
        Ok(Self {
            contract,
            input,
            gas_used,
            gas_limit,
            bytes,
        })
    }

    pub(super) fn body(&self) -> Body {
        Body::Call {
            contract: self.contract,
            gas_limit: self.gas_limit,
            input: self.input.clone(),
        }
    }

    /// What the page shows: the exact gas, and the fee that gas costs. Also
    /// the call itself, so a wallet can check it built the same bytes
    /// before it signs (it signs its own, never these).
    pub(super) fn json(&self, who: &str) -> Obj {
        Obj::new()
            .flag("ok", true)
            .num("bytes", self.bytes as u64)
            .num("gas", self.gas_used)
            .num("gas_limit", self.gas_limit)
            .big("fee", FEE_BASE + FEE_PER_GAS * u128::from(self.gas_used))
            .big(
                "fee_cap",
                FEE_BASE + FEE_PER_GAS * u128::from(self.gas_limit),
            )
            .raw("from", who)
            .str("contract", &self.contract.to_string())
            .str("input", &to_hex(&self.input))
    }
}

fn plan(node: &Node, request: &Request, caller: Address) -> Result<Plan, String> {
    let name = request
        .field("name")
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .ok_or("give the space a name")?;
    if name.len() > MAX_SPACE_NAME_LEN {
        return Err(format!("a name is at most {MAX_SPACE_NAME_LEN} bytes"));
    }
    let html = request.field("html").unwrap_or_default();
    let js = request.field("js").unwrap_or_default();
    let css = request.field("css").unwrap_or_default();
    if html.trim().is_empty() {
        return Err("add some HTML: it is the page itself".to_string());
    }
    let bytes = html.len() + js.len() + css.len();
    if bytes > MAX_SPACE_BYTES {
        return Err(format!(
            "a space holds at most {} KB in all; this one is {} KB",
            MAX_SPACE_BYTES / 1024,
            bytes.div_ceil(1024)
        ));
    }
    let mut call = Writer::new();
    match request.param("id") {
        Some(id) => {
            call = call.byte(method::UPDATE).number(parse_id(id)?);
        }
        None => call = call.byte(method::CREATE),
    }
    let input = call
        .bytes(name.as_bytes())
        .bytes(html.as_bytes())
        .bytes(js.as_bytes())
        .bytes(css.as_bytes())
        .finish();
    Plan::new(node, caller, input, bytes)
}

/// `from` (a name), and its address; with no `from` a quote runs as nobody.
/// A `0x` address is also fine for a quote: a wallet's account has
/// no name here, and signs the call itself (see `wallet.js`).
pub(super) fn who_is_calling(
    node: &Node,
    request: &Request,
) -> Result<(Option<String>, Address), String> {
    match request.param("from") {
        Some(hex) if hex.starts_with("0x") => Ok((None, account(node, hex)?)),
        Some(_) => {
            let name = person(node, request)?;
            let address = node.net.address_of(&name).unwrap_or(Address::ZERO);
            Ok((Some(name), address))
        }
        None => Ok((None, Address::ZERO)),
    }
}

/// The sending account, which must be a person's: the node runs the chain's
/// own accounts (the faucet) and does not spend from them for anyone.
pub(super) fn person(node: &Node, request: &Request) -> Result<String, String> {
    let name = sender(node, request)?;
    if node.net.is_system(&name) {
        return Err(format!(
            "`{name}` belongs to the chain; pick one of your own accounts"
        ));
    }
    Ok(name)
}

pub(super) fn queue(node: &mut Node, from: &str, plan: &Plan) -> Result<(), String> {
    node.net
        .submit_as(from, plan.body())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The contract's short error names, said so a person can act on them.
pub(super) fn friendly(why: &str) -> String {
    match why {
        "space too large" => format!("a space holds at most {} KB in all", MAX_SPACE_BYTES / 1024),
        "name taken" => "someone already has that name".to_string(),
        "already named" => "this account already has a name, and names are for good".to_string(),
        "no such post" => "there is no post with that number".to_string(),
        "bad input" => {
            "that is not valid: check the name, the text and their lengths (a name is short text with no line breaks)"
                .to_string()
        }
        other if other.ends_with("is not the owner") => {
            "only the owner can change a space".to_string()
        }
        other => other.to_string(),
    }
}

// ── Reading the contract ───────────────────────────────────────────────────
struct Info {
    owner: Address,
    created: u64,
    updated: u64,
    sizes: [u64; 3],
    name: String,
}

/// Runs a read-only call on the contract as nobody, with the most gas allowed.
fn read(node: &Node, input: &[u8]) -> Result<Vec<u8>, String> {
    node.net
        .chain()
        .contracts
        .dry_run(
            spaces_address(),
            Address::ZERO,
            next_slot(node),
            MAX_TX_GAS,
            input,
        )
        .map_err(|e| e.to_string())?
        .result
        .map_err(|e| e.to_string())
}

fn next_slot(node: &Node) -> u64 {
    node.net.chain().next_slot()
}

fn count(node: &Node) -> Result<u64, String> {
    let bytes = read(node, &[method::COUNT])?;
    Reader::new(&bytes).number().map_err(|e| e.to_string())
}

fn info(node: &Node, id: u64) -> Result<Info, String> {
    let bytes = read(node, &Writer::new().byte(method::INFO).number(id).finish())?;
    let mut out = Reader::new(&bytes);
    let bad = |e: qwill_contracts::Error| e.to_string();
    Ok(Info {
        owner: out.address().map_err(bad)?,
        created: out.number().map_err(bad)?,
        updated: out.number().map_err(bad)?,
        sizes: [
            out.number().map_err(bad)?,
            out.number().map_err(bad)?,
            out.number().map_err(bad)?,
        ],
        name: String::from_utf8_lossy(out.bytes().map_err(bad)?).into_owned(),
    })
}

fn read_file(node: &Node, id: u64, which: u8) -> Result<Vec<u8>, String> {
    read(
        node,
        &Writer::new()
            .byte(method::FILE)
            .number(id)
            .byte(which)
            .finish(),
    )
}

fn shelf_get(node: &Node, id: u64, who: Address, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let input = Writer::new()
        .byte(method::GET)
        .number(id)
        .address(who)
        .bytes(key)
        .finish();
    let bytes = read(node, &input)?;
    match bytes.split_first() {
        Some((1, value)) => Ok(Some(value.to_vec())),
        _ => Ok(None),
    }
}

fn info_json(node: &Node, id: u64, about: &Info) -> String {
    Obj::new()
        .num("id", id)
        .str("name", &about.name)
        .raw("owner", &node.party(about.owner))
        .num("created", about.created)
        .num("updated", about.updated)
        .num("html", about.sizes[0])
        .num("js", about.sizes[1])
        .num("css", about.sizes[2])
        .num("bytes", about.sizes.iter().sum())
        .str("path", &format!("/spaces/{id}/"))
        .finish()
}

fn limits_json() -> String {
    Obj::new()
        .num("max_bytes", MAX_SPACE_BYTES as u64)
        .num("max_name", MAX_SPACE_NAME_LEN as u64)
        .num("max_key", MAX_SPACE_KEY_LEN as u64)
        .num("max_value", MAX_VALUE_LEN as u64)
        .finish()
}

fn parse_id(text: &str) -> Result<u64, String> {
    text.trim()
        .parse()
        .map_err(|_| "a space number is a whole number like 3".to_string())
}

pub(super) fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_gets_the_sdk_the_style_and_the_script() {
        let page = assemble("<html><head><title>t</title></head><body><p>hi</p></body></html>");
        assert_eq!(
            page,
            "<html><head><title>t</title><script src=\"/spaces-sdk.js\"></script>\
             <link rel=\"stylesheet\" href=\"style.css\"></head>\
             <body><p>hi</p><script src=\"app.js\"></script></body></html>"
        );
    }

    #[test]
    fn a_page_with_no_head_or_body_still_gets_everything() {
        let page = assemble("<p>just a paragraph</p>");
        assert!(page.starts_with("<script src=\"/spaces-sdk.js\">"));
        assert!(page.contains("href=\"style.css\""));
        assert!(page.ends_with("<script src=\"app.js\"></script>"));
    }

    #[test]
    fn a_page_that_links_its_own_files_is_left_alone() {
        let own = "<head><link rel=stylesheet href=style.css></head>\
                   <body><script src=\"/spaces-sdk.js\"></script><script src=app.js></script></body>";
        assert_eq!(assemble(own), own);
    }

    #[test]
    fn tags_are_found_whatever_their_case() {
        let page = assemble("<HEAD></HEAD><BODY>x</BODY>");
        assert!(page.contains("</script></HEAD>") || page.contains("style.css\"></HEAD>"));
        assert!(page.ends_with("<script src=\"app.js\"></script></BODY>"));
    }

    #[test]
    fn the_policy_starts_with_the_sandbox_and_names_only_its_own_api() {
        let csp = page_csp("http://127.0.0.1:7878", 12, &[]);
        assert!(csp.starts_with("sandbox allow-scripts"));
        assert!(
            !csp.contains("allow-same-origin"),
            "that would undo the sandbox"
        );
        assert!(csp.contains("connect-src http://127.0.0.1:7878/spaces/12/api/;"));
        assert!(csp.contains("default-src 'none'"));
        assert!(csp.contains("form-action 'none'"));
        assert!(csp.ends_with("frame-ancestors 'self'"));
        let public = page_csp(
            "https://node.example.org",
            3,
            &["https://qwill.example.org".to_string()],
        );
        assert!(public.contains("connect-src https://node.example.org/spaces/3/api/;"));
        assert!(public.ends_with("frame-ancestors 'self' https://qwill.example.org"));
    }

    #[test]
    fn space_numbers_are_plain_digits() {
        assert_eq!(parse_id(" 7 "), Ok(7));
        assert!(parse_id("-1").is_err());
        assert!(parse_id("x").is_err());
    }
}
