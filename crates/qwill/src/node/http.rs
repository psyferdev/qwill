//! A very small HTTP/1.1 server, built on `std::net` only.
//!
//! Dev notes:
//! - **Why not a framework?** The node needs a handful of routes on
//!   localhost. A framework would be a large dependency to audit for that.
//!   This file is the whole protocol surface: read one request, write one
//!   response, close the connection (`Connection: close`), so there is no
//!   keep-alive or chunking to get wrong. Server-sent events (`events.rs`
//!   style streaming) simply keep the socket open and keep writing.
//! - **Inputs come from the path and query string** (`?from=alice&amount=5`),
//!   for GET and POST alike. The one exception is a POST body, read only when
//!   the client sends a `Content-Length` (never chunked), at most `MAX_BODY`
//!   bytes. It exists for signed transactions, which are too big for a URL
//!   (a contract deploy can be hundreds of kilobytes of hex).
//! - **Safe by default for a local tool:** the node binds `127.0.0.1` only,
//!   rejects any `Host` that is not localhost (so a hostile web page cannot
//!   reach it through DNS rebinding), and rejects a cross-site `Origin`
//!   (so another page cannot make your browser send a transaction).
//! - **One exception to the Origin rule.** A page that runs inside a *space* is
//!   sandboxed (see `spaces.rs`), and a sandboxed page sends `Origin: null`. That
//!   origin is accepted for `GET /spaces/…` only (read-only chain data) and for
//!   nothing else, so a space can never make a POST. Every other `null` is refused.
//! - **And one for wallets.** A browser extension's worker (Qwill Wallet)
//!   sends `Origin: chrome-extension://…`. It may GET, and POST only what a
//!   wallet needs (`WALLET_POSTS`): never an endpoint where the node signs.
//! - **A public node opens up, on purpose and by name** (`Access`, set once by
//!   `qwill devnet --public`): it also answers to the `--host` names (behind
//!   an HTTPS proxy), and lets the `--allow-origin` sites call its API from a
//!   browser (CORS, no cookies: nothing here uses them). It never answers
//!   just any Host or any Origin. A public node also has no endpoint where it
//!   signs for anyone (see `actions.rs`), so a site calling it can only read
//!   and submit transactions its visitors signed themselves.
//! - Everything is bounded: header bytes, number of headers, and a read
//!   timeout, so a stuck client cannot hold a thread forever.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::sync::OnceLock;
use std::time::Duration;

/// Who may reach this node, beyond this computer. Set once at start.
#[derive(Debug, Clone, Default)]
pub struct Access {
    /// The node runs in public mode (see `actions.rs` for what that turns off).
    pub public: bool,
    /// Extra `Host` names answered, e.g. `node.example.org` (no port: 443).
    pub hosts: Vec<String>,
    /// Sites allowed to call the API from a browser, e.g. `https://qwill.vercel.app`.
    pub origins: Vec<String>,
    /// How the world reaches this node, e.g. `https://node.example.org`. Used
    /// in the spaces' security policy; `http://<Host>` when not set.
    pub public_url: Option<String>,
    /// Take the client's address from the last `X-Forwarded-For` entry,
    /// written by our own reverse proxy. Only with a proxy in front!
    pub trust_proxy: bool,
    /// A public IPFS gateway (`https://ipfs.io`) pages may fall back to for
    /// small media files this node does not have. Added to the pages' CSP.
    pub ipfs_gateway: Option<String>,
}

static ACCESS: OnceLock<Access> = OnceLock::new();

thread_local! {
    /// The allowed other site this connection's request came from. Every
    /// connection has its own thread, so this is the request being answered.
    static CORS: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Remembers which allowed site to name in this connection's response headers.
pub fn answer_cors(origin: Option<String>) {
    CORS.with(|cell| *cell.borrow_mut() = origin);
}

fn cors_headers() -> String {
    CORS.with(|cell| match cell.borrow().as_deref() {
        Some(origin) => format!("Access-Control-Allow-Origin: {origin}\r\nVary: Origin\r\n"),
        None => String::new(),
    })
}

/// Sets the access rules. Only the first call counts.
pub fn set_access(access: Access) {
    let _ = ACCESS.set(access);
}

pub fn access() -> &'static Access {
    ACCESS.get_or_init(Access::default)
}

// ── Settings ────────────────────────────────────────────────────────────
/// Longest request line or header line we accept.
const MAX_LINE: usize = 8 * 1024;
/// Most header lines we accept.
const MAX_HEADERS: usize = 64;
/// Largest POST body we read: a signed transaction as hex (1 MiB of hex is a
/// 512 KiB transaction, far more than a transfer or a call needs).
pub const MAX_BODY: usize = 1024 * 1024;
/// Largest upload to the media store (`/api/media/upload`): one file, which
/// the Media contract caps at 32 MiB.
pub const MAX_UPLOAD: usize = qwill_contracts::MAX_MEDIA_FILE_BYTES as usize;
/// How long a large upload may take to arrive.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// Large uploads read at once; more wait (are refused, and the page retries).
const MAX_UPLOADS: usize = 4;
static UPLOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How long a client may take to send its request.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    /// The POST body (empty for GET).
    pub body: Vec<u8>,
    /// The `Host` header, which has already been checked to be this node.
    pub host: String,
    /// An allowed other site that sent this request: echo it back in
    /// `Access-Control-Allow-Origin`.
    pub cors: Option<String>,
    /// Who sent it (the proxy's word for it with `trust_proxy`).
    pub client: Option<IpAddr>,
    /// The `Range` header, for video that seeks (`bytes=START-END`).
    pub range: Option<String>,
}

impl Request {
    /// The value of a query parameter, if present and not empty.
    pub fn param(&self, key: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }

    /// A field of a form-encoded POST body (`a=1&b=%3Cp%3E`), even if it is
    /// empty. Used where a value is too big for the address, like a page's code.
    pub fn field(&self, key: &str) -> Option<String> {
        let body = std::str::from_utf8(&self.body).ok()?;
        parse_query(body)
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
}

/// Why a request was refused before routing.
pub enum Refused {
    /// Could not be read or understood.
    Bad(&'static str),
    /// Understood, but not allowed from here.
    Forbidden(&'static str),
}

/// Reads and checks one request. `port` is the port we listen on.
pub fn read_request(stream: &TcpStream, port: u16) -> Result<Request, Refused> {
    stream
        .set_read_timeout(Some(READ_TIMEOUT))
        .map_err(|_| Refused::Bad("socket"))?;
    let mut reader = BufReader::new(stream);
    // The whole request line and headers must arrive within READ_TIMEOUT,
    // not just each read: a client trickling a byte every few seconds would
    // otherwise hold a connection forever (QW-16).
    let deadline = std::time::Instant::now() + READ_TIMEOUT;
    let mut forwarded_lines = 0usize;

    let line = read_line(&mut reader, deadline)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(Refused::Bad("malformed request line"));
    };
    if !version.starts_with("HTTP/1.") {
        return Err(Refused::Bad("unsupported HTTP version"));
    }

    let (mut host, mut origin) = (String::new(), None);
    let mut forwarded: Option<String> = None;
    let mut length: Option<usize> = None;
    let mut range: Option<String> = None;
    // Only the upload route may send a body larger than a transaction.
    let max_body = if target.starts_with("/api/media/upload") {
        MAX_UPLOAD
    } else {
        MAX_BODY
    };
    for _ in 0..MAX_HEADERS {
        let header = read_line(&mut reader, deadline)?;
        if header.is_empty() {
            let mut request = finish(method, target, host, origin, port)?;
            request.range = range;
            request.client = if access().trust_proxy {
                // Our proxy sends one X-Forwarded-For line and appends the
                // address it saw last; anything before that came from the
                // client and proves nothing. More than one line means a line
                // reached us that the proxy did not write, so we cannot tell
                // who is asking (QW-17).
                forwarded
                    .filter(|_| forwarded_lines == 1)
                    .as_deref()
                    .and_then(|list| list.rsplit(',').next())
                    .and_then(|ip| ip.trim().parse().ok())
            } else {
                stream.peer_addr().ok().map(|a| a.ip())
            };
            // Only now, after Host and Origin passed, is the body read.
            if let Some(length) = length.filter(|length| *length > 0) {
                if request.method != "POST" {
                    return Err(Refused::Bad("only a POST may have a body"));
                }
                let big = length > MAX_BODY;
                if big {
                    use std::sync::atomic::Ordering;
                    if UPLOADS.fetch_add(1, Ordering::SeqCst) >= MAX_UPLOADS {
                        UPLOADS.fetch_sub(1, Ordering::SeqCst);
                        return Err(Refused::Bad("too many uploads at once; try again shortly"));
                    }
                }
                // The body too has one deadline for all of it (QW-16).
                let allowed = if big { UPLOAD_TIMEOUT } else { READ_TIMEOUT };
                let mut body = vec![0u8; length];
                let read = read_body(&mut reader, &mut body, std::time::Instant::now() + allowed);
                if big {
                    UPLOADS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                }
                read.map_err(|_| Refused::Bad("the body was shorter than Content-Length"))?;
                request.body = body;
            }
            return Ok(request);
        }
        if let Some((name, value)) = header.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                // A second Host or Content-Length is how requests get
                // smuggled past proxies: refuse it outright (QW-41).
                "host" if !host.is_empty() => {
                    return Err(Refused::Bad("more than one Host header"));
                }
                "host" => host = value.trim().to_string(),
                "origin" => origin = Some(value.trim().to_string()),
                "x-forwarded-for" => {
                    forwarded_lines += 1;
                    forwarded = Some(value.trim().to_string());
                }
                "range" => range = Some(value.trim().to_string()),
                "content-length" if length.is_some() => {
                    return Err(Refused::Bad("more than one Content-Length header"));
                }
                "content-length" => {
                    let parsed: usize = value
                        .trim()
                        .parse()
                        .map_err(|_| Refused::Bad("Content-Length is not a number"))?;
                    if parsed > max_body {
                        return Err(Refused::Bad("the body is too large"));
                    }
                    length = Some(parsed);
                }
                "transfer-encoding" => {
                    return Err(Refused::Bad("chunked bodies are not supported"));
                }
                _ => {}
            }
        }
    }
    Err(Refused::Bad("too many headers"))
}

/// The POSTs a browser-extension wallet may make (see `finish`).
const WALLET_POSTS: [&str; 6] = [
    "/api/submit",
    "/api/faucet",
    "/api/contract/quote",
    "/api/contract/read",
    "/api/media/quote",
    "/api/deploy/quote",
];

fn finish(
    method: &str,
    target: &str,
    host: String,
    origin: Option<String>,
    port: u16,
) -> Result<Request, Refused> {
    let rules = access();
    let named = |name: &str| rules.hosts.iter().any(|h| h.eq_ignore_ascii_case(name));
    if !is_local(&host, port) && !named(&host) {
        return Err(Refused::Forbidden(if rules.hosts.is_empty() {
            "this node only answers on localhost"
        } else {
            "this node does not answer to that name"
        }));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = percent_decode(path);
    let method = method.to_ascii_uppercase();
    let mut cors = None;
    if let Some(origin) = &origin {
        // A sandboxed space page may read (GET) its own space, and nothing more.
        let space_read = origin == "null"
            && method == "GET"
            && (path.starts_with("/spaces/") || path.starts_with("/media/"));
        let local = origin
            .strip_prefix("http://")
            .is_some_and(|theirs| is_local(theirs, port));
        // The node's own pages, reached through its public name.
        let own = ["https://", "http://"]
            .iter()
            .any(|scheme| origin.strip_prefix(scheme).is_some_and(named));
        let allowed = rules.origins.iter().any(|o| o == origin);
        // A wallet extension (Qwill Wallet) calls from its own worker: it may
        // read, and send what a wallet sends, but never reach the endpoints
        // where a devnet node signs for its own accounts.
        let wallet = (origin.starts_with("chrome-extension://")
            || origin.starts_with("moz-extension://"))
            && (method == "GET" || WALLET_POSTS.contains(&path.as_str()));
        // JSON-RPC is for any page (a dapp, an explorer elsewhere): it only
        // reads, and takes transactions already signed. No cookies or
        // sign-ins exist that another site could ride on.
        let rpc = path == "/rpc" && (method == "POST" || method == "OPTIONS");
        if allowed || rpc {
            cors = Some(origin.clone());
        } else if !space_read && !local && !own && !wallet {
            return Err(Refused::Forbidden("requests from other sites are refused"));
        }
    }
    Ok(Request {
        method,
        path,
        query: parse_query(query),
        body: Vec::new(),
        host,
        cors,
        client: None,
        range: None,
    })
}

/// `localhost:PORT` or `127.0.0.1:PORT` (also `[::1]`). With port 0 ("pick
/// one for me") the real port is only known after binding, and `port` here
/// is always the real one.
fn is_local(host: &str, port: u16) -> bool {
    ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .any(|name| host == format!("{name}:{port}"))
}

/// Fills `body` before `deadline`, or fails.
fn read_body(
    reader: &mut BufReader<&TcpStream>,
    body: &mut [u8],
    deadline: std::time::Instant,
) -> std::io::Result<()> {
    let mut filled = 0;
    while filled < body.len() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        reader.get_ref().set_read_timeout(Some(left))?;
        match reader.read(&mut body[filled..])? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => filled += n,
        }
    }
    Ok(())
}

/// One line of at most `MAX_LINE` bytes, read before `deadline`.
fn read_line(
    reader: &mut BufReader<&TcpStream>,
    deadline: std::time::Instant,
) -> Result<String, Refused> {
    let mut line = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(Refused::Bad("the request took too long to arrive"));
        }
        reader
            .get_ref()
            .set_read_timeout(Some(left))
            .map_err(|_| Refused::Bad("socket"))?;
        let buffer = reader
            .fill_buf()
            .map_err(|_| Refused::Bad("could not read the request"))?;
        if buffer.is_empty() {
            return Err(Refused::Bad("connection closed"));
        }
        let (take, done) = match buffer.iter().position(|&b| b == b'\n') {
            Some(at) => (at + 1, true),
            None => (buffer.len(), false),
        };
        line.extend_from_slice(&buffer[..take]);
        reader.consume(take);
        if line.len() > MAX_LINE {
            return Err(Refused::Bad("line too long"));
        }
        if done {
            let text = String::from_utf8(line).map_err(|_| Refused::Bad("not text"))?;
            return Ok(text.trim_end().to_string());
        }
    }
}

pub fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

/// `%41` becomes `A` and `+` becomes a space. Bad escapes are kept as typed.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(high), Some(low)) => {
                    out.push(high * 16 + low);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|d| d as u8)
}

// ── Responses ───────────────────────────────────────────────────────────
/// What every page of the app may load and do.
pub const APP_CSP: &str = "default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

/// The app's policy, with the IPFS gateway (if any) allowed for pictures and
/// video, so a page can fall back to it.
pub fn app_csp() -> String {
    match &access().ipfs_gateway {
        Some(gateway) => APP_CSP
            .replace(
                "img-src 'self' data: blob:",
                &format!("img-src 'self' data: blob: {gateway}"),
            )
            .replace(
                "media-src 'self' blob:",
                &format!("media-src 'self' blob: {gateway}"),
            ),
        None => APP_CSP.to_string(),
    }
}

/// Writes a complete response and flushes it.
pub fn respond(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    respond_with(stream, status, content_type, body, &app_csp(), &[])
}

/// Like `respond`, with its own Content-Security-Policy and extra headers.
/// Used for spaces (`spaces.rs`), whose pages need a different policy. The
/// extra headers come from our own code, never from the request.
pub fn respond_with(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    csp: &str,
    extra: &[(&str, &str)],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: {csp}\r\n",
        body.len()
    )?;
    // Everything is fresh unless the caller says otherwise (media is forever).
    if !extra
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("Cache-Control"))
    {
        stream.write_all(b"Cache-Control: no-store\r\n")?;
    }
    for (name, value) in extra {
        write!(stream, "{name}: {value}\r\n")?;
    }
    if !extra
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("Access-Control-Allow-Origin"))
    {
        stream.write_all(cors_headers().as_bytes())?;
    }
    stream.write_all(b"Connection: close\r\n\r\n")?;
    stream.write_all(body)?;
    stream.flush()
}

/// The header that starts a server-sent-events stream; events follow.
pub fn start_event_stream(stream: &mut TcpStream) -> std::io::Result<()> {
    stream.write_all(
        format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/event-stream\r\n\
             Cache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\n\
             {}Connection: keep-alive\r\n\r\n",
            cors_headers()
        )
        .as_bytes(),
    )?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_decode() {
        assert_eq!(percent_decode("a%20b+c%2Fd"), "a b c/d");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn queries_split_into_pairs() {
        let query = parse_query("from=alice&to=0x12&amount=5&flag");
        assert_eq!(query.len(), 4);
        assert_eq!(query[0], ("from".to_string(), "alice".to_string()));
        assert_eq!(query[3], ("flag".to_string(), String::new()));
    }

    #[test]
    fn only_localhost_is_local() {
        assert!(is_local("localhost:7878", 7878));
        assert!(is_local("127.0.0.1:7878", 7878));
        assert!(!is_local("127.0.0.1:9999", 7878));
        assert!(!is_local("evil.example:7878", 7878));
        assert!(!is_local("", 7878));
    }
}
