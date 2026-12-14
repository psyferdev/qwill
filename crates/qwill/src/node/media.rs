//! The media store: the files the Media contract's CIDs point at.
//!
//! ```text
//!   POST /api/media/quote   ?from=0x…|name   (body: cid, size, type)  gas and the call to sign
//!   POST /api/media/send    ?from=name       the same, signed by the node (local devnets only)
//!   GET  /api/media/info    ?cid=bafkrei…    what the chain knows about a file
//!   GET  /api/media/mine    ?who=…&start=N   the files an account paid for, newest first
//!   POST /api/media/upload  ?cid=bafkrei…    (body: the file itself) keep a file the chain paid for
//!   GET  /media/<cid>                        the file, with the type the chain recorded
//! ```
//!
//! How a file gets here: the browser shrinks it, hashes it, pays for its CID
//! with a Media `ADD` call, and once that is in a block uploads the bytes. The
//! node keeps only files the chain has paid for, and only bytes that hash to
//! the CID, so nobody can fill its disk for free or swap a file.
//!
//! Where the bytes live:
//! - With `--data DIR`, in `DIR/media/<sha256 hex>`; without it, in memory
//!   (up to `MEMORY_CAP`, for a devnet).
//! - With `--ipfs URL` (an IPFS node's RPC address, usually
//!   `http://127.0.0.1:5001`), files up to `IPFS_BLOCK` (1 MiB) are also put
//!   on IPFS as one raw block and pinned. Their CID is the same one the
//!   chain holds, so any IPFS gateway can serve them. Unless `--ipfs-keep`
//!   is given, the node then does NOT keep its own copy: that is the
//!   offload. When someone asks for one, the node fetches it back from IPFS,
//!   checks the hash, and keeps it in a small cache (`CACHE_CAP`).
//! - Bigger files always stay on the node.
//!
//! Dev notes:
//! - File work happens on the connection threads; only "what does the chain
//!   say about this CID?" goes to the node thread (see `mod.rs`).
//! - The IPFS client is plain HTTP/1.1 over a socket (the RPC is local, so
//!   there is no TLS), with chunked replies decoded. It is tested against a
//!   stand-in for Kubo, not a real one.
//! - Files are served with the chain's type, `nosniff`, a sandbox CSP (an SVG
//!   opened directly runs no script), any origin may read them (they are
//!   public and checked by hash), and they are cached for a year: a CID's
//!   bytes never change.

use super::actions::{account, need, Reply};
use super::http::{self, Request};
use super::json::{array, Obj};
use super::spaces::{friendly, person, queue, who_is_calling, Plan};
use super::state::Node;
use qwill_chain::{media_address, FEE_PER_GAS, MAX_TX_GAS};
use qwill_contracts::{
    check_media_cid, media_file_gas, media_method as method, Address, Reader, Writer, IPFS_BLOCK,
    MAX_MEDIA_FILE_BYTES, MEDIA_CID_LEN, MEDIA_CID_PREFIX,
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

// ── Settings ────────────────────────────────────────────────────────────
/// Most bytes a node without `--data` keeps in memory.
const MEMORY_CAP: usize = 512 * 1024 * 1024;
/// Most bytes of files fetched back from IPFS kept for the next visitor.
const CACHE_CAP: usize = 64 * 1024 * 1024;
/// How long the IPFS node may take to answer.
const IPFS_TIMEOUT: Duration = Duration::from_secs(15);
/// Most CIDs one `/api/media/mine` returns.
const PAGE: u64 = 50;

/// How the node treats IPFS (`--ipfs`, `--ipfs-keep`).
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// The IPFS node's RPC address, e.g. `http://127.0.0.1:5001`.
    pub ipfs: Option<String>,
    /// Keep our own copy of files that are on IPFS too.
    pub keep_local: bool,
}

// ── CIDs as text ────────────────────────────────────────────────────────
const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// A CID as IPFS writes it: `b` then lowercase base32, no padding.
pub fn cid_text(cid: &[u8]) -> String {
    let mut out = String::with_capacity(1 + cid.len() * 8 / 5 + 1);
    out.push('b');
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in cid {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// The CID in `text`, if it is one the Media contract takes.
pub fn parse_cid(text: &str) -> Option<[u8; MEDIA_CID_LEN]> {
    let body = text.trim().strip_prefix('b')?;
    let mut out = Vec::with_capacity(MEDIA_CID_LEN);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for c in body.bytes() {
        let value = BASE32.iter().position(|&b| b == c)? as u32;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    // Leftover bits must be padding zeros, so each CID has one spelling.
    if buffer != 0 {
        return None;
    }
    let cid: [u8; MEDIA_CID_LEN] = out.try_into().ok()?;
    check_media_cid(&cid).ok()?;
    Some(cid)
}

/// The CID of these bytes.
pub fn cid_of(bytes: &[u8]) -> [u8; MEDIA_CID_LEN] {
    let mut cid = [0u8; MEDIA_CID_LEN];
    cid[..4].copy_from_slice(&MEDIA_CID_PREFIX);
    cid[4..].copy_from_slice(&Sha256::digest(bytes));
    cid
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ── What the chain says ─────────────────────────────────────────────────
/// A file the chain has paid for.
#[derive(Debug, Clone)]
pub struct Known {
    pub owner: Address,
    pub size: u64,
    pub slot: u64,
    pub kind: String,
}

fn read(node: &Node, input: &[u8]) -> Result<Vec<u8>, String> {
    let chain = node.net.chain();
    chain
        .contracts
        .dry_run(
            media_address(),
            Address::ZERO,
            chain.next_slot(),
            MAX_TX_GAS,
            input,
        )
        .map_err(|e| e.to_string())?
        .result
        .map_err(|e| friendly(&e.to_string()))
}

/// What the chain knows about `cid`, or `None` if nobody paid for it.
pub fn known(node: &Node, cid: &[u8]) -> Result<Option<Known>, String> {
    let out = read(node, &Writer::new().byte(method::INFO).bytes(cid).finish())?;
    let mut r = Reader::new(&out);
    if r.byte().map_err(|e| e.to_string())? != 1 {
        return Ok(None);
    }
    let bad = |e: qwill_contracts::Error| e.to_string();
    Ok(Some(Known {
        owner: r.address().map_err(bad)?,
        size: r.number().map_err(bad)?,
        slot: r.number().map_err(bad)?,
        kind: String::from_utf8_lossy(r.bytes().map_err(bad)?).into_owned(),
    }))
}

fn known_json(node: &Node, cid: &[u8], known: &Known) -> Obj {
    Obj::new()
        .str("cid", &cid_text(cid))
        .raw("owner", &node.party(known.owner))
        .num("size", known.size)
        .num("slot", known.slot)
        .str("type", &known.kind)
        .str("url", &format!("/media/{}", cid_text(cid)))
        .flag("ipfs", known.size <= IPFS_BLOCK)
}

// ── Routes on the node thread ───────────────────────────────────────────
pub fn handle(node: &mut Node, request: &Request) -> Option<Reply> {
    Some(match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/api/media/info") => info(node, request),
        ("GET", "/api/media/mine") => mine(node, request),
        ("POST", "/api/media/quote") => quote(node, request),
        ("POST", "/api/media/send") => send(node, request),
        _ => return None,
    })
}

fn cid_param(request: &Request) -> Result<[u8; MEDIA_CID_LEN], String> {
    let text = request
        .param("cid")
        .map(str::to_string)
        .or_else(|| request.field("cid").filter(|c| !c.is_empty()))
        .ok_or("say which file: cid=bafkrei…")?;
    parse_cid(&text).ok_or_else(|| {
        format!(
            "`{text}` is not a file CID (Qwill uses CIDv1, raw, sha2-256: they start with bafkrei)"
        )
    })
}

/// `info`, for a space (`/spaces/<id>/api/media/info`).
pub fn read_info(node: &Node, request: &Request) -> Reply {
    info(node, request)
}

fn info(node: &Node, request: &Request) -> Reply {
    let cid = cid_param(request)?;
    Ok(match known(node, &cid)? {
        Some(k) => known_json(node, &cid, &k)
            .flag("ok", true)
            .flag("known", true)
            .finish(),
        None => Obj::new()
            .flag("ok", true)
            .flag("known", false)
            .str("cid", &cid_text(&cid))
            .finish(),
    })
}

fn mine(node: &Node, request: &Request) -> Reply {
    let who = account(node, need(request, "who")?)?;
    let start: u64 = request
        .param("start")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let out = read(
        node,
        &Writer::new()
            .byte(method::BY_OWNER)
            .address(who)
            .number(start)
            .number(PAGE)
            .finish(),
    )?;
    let mut r = Reader::new(&out);
    let total = r.number().map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    while let Ok(cid) = r.bytes() {
        if let Some(k) = known(node, cid)? {
            files.push(known_json(node, cid, &k).finish());
        }
    }
    Ok(Obj::new()
        .flag("ok", true)
        .num("total", total)
        .raw("files", &array(files))
        .finish())
}

/// The `ADD` call the body asks for: `cid`, `size` and `type`.
fn add_input(request: &Request) -> Result<([u8; MEDIA_CID_LEN], u64, String, Vec<u8>), String> {
    let cid = cid_param(request)?;
    let size: u64 = request
        .field("size")
        .and_then(|s| s.trim().parse().ok())
        .ok_or("say how big the file is: size=<bytes>")?;
    if size == 0 || size > MAX_MEDIA_FILE_BYTES {
        return Err(format!(
            "a file is 1 byte to {} MiB",
            MAX_MEDIA_FILE_BYTES / (1024 * 1024)
        ));
    }
    let kind = request
        .field("type")
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .ok_or("say what kind of file it is: type=image/webp")?;
    if !type_ok(&kind) {
        return Err(format!(
            "`{kind}` cannot be stored: pictures, video, sound, fonts and PDFs only"
        ));
    }
    let input = Writer::new()
        .byte(method::ADD)
        .bytes(&cid)
        .number(size)
        .bytes(kind.as_bytes())
        .finish();
    Ok((cid, size, kind, input))
}

/// The contract is the judge; this only gives a friendlier message first.
fn type_ok(kind: &str) -> bool {
    let allowed = ["image/", "video/", "audio/", "font/"];
    let ok = allowed
        .iter()
        .any(|p| kind.len() > p.len() && kind.starts_with(p))
        || kind == "application/pdf";
    ok && kind.matches('/').count() == 1 && kind.len() <= 64
}

/// The fee for a file of `size` bytes, before the call's own gas.
fn size_fee(size: u64) -> u128 {
    FEE_PER_GAS * u128::from(media_file_gas(size))
}

fn quote(node: &Node, request: &Request) -> Reply {
    let (_, caller) = who_is_calling(node, request)?;
    let (cid, size, kind, input) = add_input(request)?;
    if let Some(k) = known(node, &cid)? {
        // Same bytes, same CID: someone already paid. Just use it.
        return Ok(known_json(node, &cid, &k)
            .flag("ok", true)
            .flag("exists", true)
            .finish());
    }
    let plan = Plan::for_contract(node, media_address(), caller, input, size as usize)?;
    Ok(plan
        .json(&node.party(caller))
        .flag("exists", false)
        .str("cid", &cid_text(&cid))
        .str("type", &kind)
        .big("size_fee", size_fee(size))
        .str("what", &format!("keep a {} file ({})", kind, human(size)))
        .finish())
}

fn send(node: &mut Node, request: &Request) -> Reply {
    let from = person(node, request)?;
    let caller = node.net.address_of(&from).unwrap_or(Address::ZERO);
    let (cid, size, kind, input) = add_input(request)?;
    if let Some(k) = known(node, &cid)? {
        return Ok(known_json(node, &cid, &k)
            .flag("ok", true)
            .flag("exists", true)
            .finish());
    }
    let plan = Plan::for_contract(node, media_address(), caller, input, size as usize)?;
    queue(node, &from, &plan)?;
    Ok(plan
        .json(&node.party(caller))
        .flag("exists", false)
        .str("cid", &cid_text(&cid))
        .str("type", &kind)
        .str(
            "message",
            &format!("{from} is paying for a {kind} file; upload it once the next block lands"),
        )
        .finish())
}

/// `12.3 KB`, `4.0 MB`.
fn human(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

// ── The store ───────────────────────────────────────────────────────────
/// Files kept in memory, oldest first out when over `cap` (a cache), or
/// refused when over it (a devnet's only copy).
struct Memory {
    files: HashMap<[u8; 32], Arc<Vec<u8>>>,
    order: VecDeque<[u8; 32]>,
    bytes: usize,
    cap: usize,
}

impl Memory {
    fn new(cap: usize) -> Self {
        Self {
            files: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            cap,
        }
    }

    fn get(&self, digest: &[u8; 32]) -> Option<Arc<Vec<u8>>> {
        self.files.get(digest).cloned()
    }

    /// Keeps `bytes`; as a cache, drops the oldest to make room.
    fn put(&mut self, digest: [u8; 32], bytes: Arc<Vec<u8>>, evict: bool) -> Result<(), String> {
        if self.files.contains_key(&digest) {
            return Ok(());
        }
        if bytes.len() > self.cap {
            return Err("that file is bigger than this node keeps in memory".to_string());
        }
        while self.bytes + bytes.len() > self.cap {
            if !evict {
                return Err(format!(
                    "this node keeps files in memory and is full ({} MB); start it with --data to keep more",
                    self.cap / (1024 * 1024)
                ));
            }
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(gone) = self.files.remove(&old) {
                self.bytes -= gone.len();
            }
        }
        self.bytes += bytes.len();
        self.order.push_back(digest);
        self.files.insert(digest, bytes);
        Ok(())
    }
}

/// Where a file ended up after an upload.
pub struct Kept {
    pub on_node: bool,
    pub on_ipfs: bool,
    /// Why IPFS did not take it, if it was meant to.
    pub ipfs_error: Option<String>,
}

pub struct Store {
    dir: Option<PathBuf>,
    /// The only copy, for a node without `--data`.
    memory: Mutex<Memory>,
    /// Files fetched back from IPFS.
    cache: Mutex<Memory>,
    ipfs: Option<Ipfs>,
    keep_local: bool,
}

impl Store {
    pub fn open(data: Option<&std::path::Path>, settings: &Settings) -> Result<Self, String> {
        let dir = match data {
            Some(data) => {
                let dir = data.join("media");
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
                Some(dir)
            }
            None => None,
        };
        let ipfs = settings.ipfs.as_deref().map(Ipfs::new).transpose()?;
        Ok(Self {
            dir,
            memory: Mutex::new(Memory::new(MEMORY_CAP)),
            cache: Mutex::new(Memory::new(CACHE_CAP)),
            ipfs,
            keep_local: settings.keep_local,
        })
    }

    fn path(&self, digest: &[u8; 32]) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(hex(digest)))
    }

    fn local(&self, digest: &[u8; 32]) -> Option<Arc<Vec<u8>>> {
        match self.path(digest) {
            Some(path) => std::fs::read(path).ok().map(Arc::new),
            None => self
                .memory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(digest),
        }
    }

    fn keep_local(&self, digest: [u8; 32], bytes: &Arc<Vec<u8>>) -> Result<(), String> {
        match self.path(&digest) {
            Some(path) => {
                if path.exists() {
                    return Ok(());
                }
                // Write beside it, then rename: a crash never leaves half a file.
                let partial = path.with_extension("partial");
                std::fs::write(&partial, bytes.as_slice())
                    .and_then(|()| std::fs::rename(&partial, &path))
                    .map_err(|e| format!("cannot keep the file: {e}"))
            }
            None => self
                .memory
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put(digest, Arc::clone(bytes), false),
        }
    }

    /// Keeps `bytes`, already checked against `cid`.
    pub fn put(&self, cid: &[u8; MEDIA_CID_LEN], bytes: Vec<u8>) -> Result<Kept, String> {
        let digest: [u8; 32] = cid[4..].try_into().expect("36-byte CID");
        let bytes = Arc::new(bytes);
        let mut kept = Kept {
            on_node: false,
            on_ipfs: false,
            ipfs_error: None,
        };
        if let Some(ipfs) = self
            .ipfs
            .as_ref()
            .filter(|_| bytes.len() as u64 <= IPFS_BLOCK)
        {
            match ipfs.put(cid, &bytes) {
                Ok(()) => kept.on_ipfs = true,
                Err(e) => kept.ipfs_error = Some(e),
            }
        }
        if kept.on_ipfs && !self.keep_local {
            // Offloaded: IPFS holds it. Keep it warm for the first visitors.
            let _ = self
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .put(digest, bytes, true);
        } else {
            self.keep_local(digest, &bytes)?;
            kept.on_node = true;
        }
        Ok(kept)
    }

    /// The file's bytes: ours, the cache's, or IPFS's (checked by hash).
    pub fn get(
        &self,
        cid: &[u8; MEDIA_CID_LEN],
        size: u64,
    ) -> Result<Option<Arc<Vec<u8>>>, String> {
        let digest: [u8; 32] = cid[4..].try_into().expect("36-byte CID");
        if let Some(bytes) = self.local(&digest) {
            return Ok(Some(bytes));
        }
        let cached = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&digest);
        if cached.is_some() {
            return Ok(cached);
        }
        let Some(ipfs) = self.ipfs.as_ref().filter(|_| size <= IPFS_BLOCK) else {
            return Ok(None);
        };
        let bytes = ipfs.get(cid)?;
        if cid_of(&bytes) != *cid {
            return Err("IPFS sent bytes that do not match the CID".to_string());
        }
        let bytes = Arc::new(bytes);
        let _ = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .put(digest, Arc::clone(&bytes), true);
        Ok(Some(bytes))
    }
}

// ── Routes on the connection thread ─────────────────────────────────────
/// What the node thread is asked before touching a file.
pub type Lookup = Result<Option<Known>, String>;

/// `POST /api/media/upload?cid=…`: keeps a paid-for file.
pub fn upload(
    stream: &mut TcpStream,
    store: &Store,
    request: &Request,
    lookup: impl FnOnce([u8; MEDIA_CID_LEN]) -> Option<Lookup>,
) -> std::io::Result<()> {
    let json = "application/json";
    let fail = |stream: &mut TcpStream, status: u16, message: &str| {
        let body = Obj::new().flag("ok", false).str("error", message).finish();
        http::respond(stream, status, json, body.as_bytes())
    };
    let Some(cid) = request.param("cid").and_then(parse_cid) else {
        return fail(stream, 400, "say which file: ?cid=bafkrei…");
    };
    let known = match lookup(cid) {
        Some(Ok(Some(known))) => known,
        Some(Ok(None)) => {
            return fail(
                stream,
                409,
                "the chain has not paid for that file yet: send the Media call, wait for its block, then upload",
            )
        }
        Some(Err(e)) => return fail(stream, 400, &e),
        None => return fail(stream, 500, "the node has stopped"),
    };
    if request.body.len() as u64 != known.size {
        return fail(
            stream,
            400,
            &format!(
                "the chain says this file is {} bytes; {} arrived",
                known.size,
                request.body.len()
            ),
        );
    }
    if cid_of(&request.body) != cid {
        return fail(stream, 400, "those bytes do not match the CID");
    }
    match store.put(&cid, request.body.clone()) {
        Ok(kept) => {
            let mut obj = Obj::new()
                .flag("ok", true)
                .str("cid", &cid_text(&cid))
                .num("size", known.size)
                .str("type", &known.kind)
                .str("url", &format!("/media/{}", cid_text(&cid)))
                .flag("on_node", kept.on_node)
                .flag("on_ipfs", kept.on_ipfs);
            if let Some(e) = kept.ipfs_error {
                obj = obj.str("ipfs_error", &e);
            }
            http::respond(stream, 200, json, obj.finish().as_bytes())
        }
        Err(e) => fail(stream, 503, &e),
    }
}

/// `GET /media/<cid>`: the file, as the chain described it.
pub fn serve(
    stream: &mut TcpStream,
    store: &Store,
    request: &Request,
    lookup: impl FnOnce([u8; MEDIA_CID_LEN]) -> Option<Lookup>,
) -> std::io::Result<()> {
    let text = request.path.trim_start_matches("/media/");
    let Some(cid) = parse_cid(text) else {
        return http::respond(stream, 404, "text/plain", b"not a file CID");
    };
    let known = match lookup(cid) {
        Some(Ok(Some(known))) => known,
        Some(Ok(None)) => {
            return http::respond(stream, 404, "text/plain", b"nobody has paid for that file")
        }
        Some(Err(e)) => return http::respond(stream, 400, "text/plain", e.as_bytes()),
        None => return http::respond(stream, 500, "text/plain", b"the node has stopped"),
    };
    let bytes = match store.get(&cid, known.size) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return http::respond(
                stream,
                404,
                "text/plain",
                b"this node does not have that file",
            )
        }
        Err(e) => return http::respond(stream, 502, "text/plain", e.as_bytes()),
    };
    let etag = format!("\"{}\"", cid_text(&cid));
    let mut headers = vec![
        (
            "Cache-Control",
            "public, max-age=31536000, immutable".to_string(),
        ),
        ("Access-Control-Allow-Origin", "*".to_string()),
        ("Cross-Origin-Resource-Policy", "cross-origin".to_string()),
        ("Accept-Ranges", "bytes".to_string()),
        ("ETag", etag),
    ];
    let csp = "default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'; sandbox";
    let (status, body) = match request.range.as_deref().map(|r| range(r, bytes.len())) {
        None => (200, &bytes[..]),
        Some(Some((start, end))) => {
            headers.push((
                "Content-Range",
                format!("bytes {start}-{end}/{}", bytes.len()),
            ));
            (206, &bytes[start..=end])
        }
        Some(None) => {
            headers.push(("Content-Range", format!("bytes */{}", bytes.len())));
            (416, &[][..])
        }
    };
    let extra: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    http::respond_with(stream, status, &known.kind, body, csp, &extra)
}

/// One `bytes=START-END` range (either end may be missing) within `len`.
fn range(header: &str, len: usize) -> Option<(usize, usize)> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || len == 0 {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    let (start, end) = match (start.trim(), end.trim()) {
        ("", suffix) => {
            let n: usize = suffix.parse().ok()?;
            (len.saturating_sub(n), len - 1)
        }
        (s, "") => (s.parse().ok()?, len - 1),
        (s, e) => (s.parse().ok()?, e.parse::<usize>().ok()?.min(len - 1)),
    };
    (start <= end && start < len).then_some((start, end))
}

// ── IPFS (Kubo's RPC) ───────────────────────────────────────────────────
struct Ipfs {
    /// `host:port`.
    authority: String,
    /// Anything before `/api/v0` in the address.
    prefix: String,
}

impl Ipfs {
    fn new(url: &str) -> Result<Self, String> {
        let rest = url.trim_end_matches('/').strip_prefix("http://").ok_or_else(|| {
            format!("--ipfs takes the IPFS node's RPC address, like http://127.0.0.1:5001, not `{url}`")
        })?;
        let (authority, prefix) = match rest.split_once('/') {
            Some((a, p)) => (a.to_string(), format!("/{p}")),
            None => (rest.to_string(), String::new()),
        };
        if authority.is_empty() {
            return Err("--ipfs needs a host, like http://127.0.0.1:5001".to_string());
        }
        Ok(Self { authority, prefix })
    }

    /// Puts one raw block and pins it; IPFS must agree on the CID.
    fn put(&self, cid: &[u8], bytes: &[u8]) -> Result<(), String> {
        let boundary = format!("qwill-media-{}", hex(&Sha256::digest(cid)[..12]));
        let mut body = Vec::with_capacity(bytes.len() + 256);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"data\"; filename=\"data\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let (status, reply) = self.post(
            "/api/v0/block/put?cid-codec=raw&mhtype=sha2-256&mhlen=32&pin=true",
            Some(&format!("multipart/form-data; boundary={boundary}")),
            &body,
        )?;
        let reply = String::from_utf8_lossy(&reply);
        if status != 200 {
            return Err(format!(
                "IPFS refused the block ({status}): {}",
                reply.trim()
            ));
        }
        let want = cid_text(cid);
        if reply.contains(&format!("\"Key\":\"{want}\"")) {
            Ok(())
        } else {
            Err(format!("IPFS gave the block another CID: {}", reply.trim()))
        }
    }

    fn get(&self, cid: &[u8]) -> Result<Vec<u8>, String> {
        let (status, reply) = self.post(
            &format!("/api/v0/block/get?arg={}", cid_text(cid)),
            None,
            &[],
        )?;
        if status == 200 {
            Ok(reply)
        } else {
            Err(format!(
                "IPFS could not find the file ({status}): {}",
                String::from_utf8_lossy(&reply).trim()
            ))
        }
    }

    /// One POST (Kubo's RPC takes POST only); the status and the body.
    fn post(
        &self,
        path: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<(u16, Vec<u8>), String> {
        let down = |e: std::io::Error| format!("cannot reach IPFS at {}: {e}", self.authority);
        let address = self
            .authority
            .to_socket_addrs()
            .map_err(down)?
            .next()
            .ok_or_else(|| format!("cannot resolve {}", self.authority))?;
        let mut stream = TcpStream::connect_timeout(&address, IPFS_TIMEOUT).map_err(down)?;
        stream.set_read_timeout(Some(IPFS_TIMEOUT)).map_err(down)?;
        stream.set_write_timeout(Some(IPFS_TIMEOUT)).map_err(down)?;
        let mut head = format!(
            "POST {}{path} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.prefix,
            self.authority,
            body.len()
        );
        if let Some(kind) = content_type {
            head.push_str(&format!("Content-Type: {kind}\r\n"));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).map_err(down)?;
        stream.write_all(body).map_err(down)?;
        let mut reply = Vec::new();
        stream
            .take(MAX_MEDIA_FILE_BYTES + 64 * 1024)
            .read_to_end(&mut reply)
            .map_err(down)?;
        parse_reply(&reply)
    }
}

/// A whole HTTP/1.1 reply: its status and its body (chunked or not).
fn parse_reply(reply: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let bad = || "IPFS sent a reply that is not HTTP".to_string();
    let split = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(bad)?;
    let head = std::str::from_utf8(&reply[..split]).map_err(|_| bad())?;
    let body = &reply[split + 4..];
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(bad)?;
    let chunked = lines.any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.trim().eq_ignore_ascii_case("chunked")
        })
    });
    if !chunked {
        return Ok((status, body.to_vec()));
    }
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let line_end = body[at..]
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(bad)?
            + at;
        let size_text = std::str::from_utf8(&body[at..line_end]).map_err(|_| bad())?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| bad())?;
        at = line_end + 2;
        if size == 0 {
            return Ok((status, out));
        }
        let end = at
            .checked_add(size)
            .filter(|e| *e <= body.len())
            .ok_or_else(bad)?;
        out.extend_from_slice(&body[at..end]);
        at = end + 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cids_read_back_as_written_and_match_ipfs() {
        // `ipfs block put --cid-codec raw` of the 5 bytes "hello".
        let cid = cid_of(b"hello");
        let text = cid_text(&cid);
        assert_eq!(
            text,
            "bafkreibm6jg3ux5qumhcn2b3flc3tyu6dmlb4xa7u5bf44yegnrjhc4yeq"
        );
        assert_eq!(parse_cid(&text), Some(cid));
        assert_eq!(parse_cid("Bafkrei"), None);
        assert_eq!(parse_cid(&text[..text.len() - 1]), None);
        // The last letter carries padding bits; another spelling is refused.
        let mut other = text.clone();
        other.pop();
        other.push('r');
        assert_eq!(parse_cid(&other), None);
    }

    #[test]
    fn ranges_are_read_like_browsers_send_them() {
        assert_eq!(range("bytes=0-", 10), Some((0, 9)));
        assert_eq!(range("bytes=2-5", 10), Some((2, 5)));
        assert_eq!(range("bytes=8-100", 10), Some((8, 9)));
        assert_eq!(range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(range("bytes=10-", 10), None);
        assert_eq!(range("bytes=0-1,4-5", 10), None);
        assert_eq!(range("items=0-1", 10), None);
    }

    #[test]
    fn chunked_replies_are_put_back_together() {
        let reply = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(parse_reply(reply).unwrap(), (200, b"hello world".to_vec()));
        let plain = b"HTTP/1.1 500 Internal\r\nContent-Length: 2\r\n\r\nno";
        assert_eq!(parse_reply(plain).unwrap(), (500, b"no".to_vec()));
    }
}
