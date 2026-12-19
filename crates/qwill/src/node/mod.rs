//! `qwill devnet --serve`: the devnet, with a front end.
//!
//! The same devnet that `qwill devnet` prints runs here too, and a small web
//! server on your own machine lets a browser watch it and use it: send coins
//! and tokens, make wallets, rotate vote keys, follow the epochs.
//!
//! ```text
//!   browser ── GET /api/state ─────► snapshot of everything (JSON)
//!           ◄─ GET /api/events ───── "something changed" pings (SSE)
//!           ── POST /api/send?… ───► queue a transaction (see actions.rs)
//! ```
//!
//! Files: `http.rs` (the protocol), `json.rs` (writing JSON), `state.rs`
//! (the node and its snapshot), `actions.rs` (what buttons do), `assets.rs`
//! (the web page itself).
//!
//! Dev notes:
//! - **One thread owns the chain.** The node thread holds the `Node` (and so
//!   every key) and does two things: play a slot when the clock says so, and
//!   run "jobs" that connection threads send it ("give me a snapshot",
//!   "queue this transfer"). No locks around chain state, nothing half
//!   updated, and the signing keys never need to be shared between threads
//!   (they are not `Send`, so this is also the only shape that compiles).
//! - **Pings, not diffs.** The event stream only says "version N exists"; the
//!   page then fetches the full snapshot. Simple to get right, and it heals
//!   itself after a dropped connection.
//! - **Local only.** Binds `127.0.0.1`, checks `Host` and `Origin` (see
//!   `http.rs`). The devnet holds every account's key, so never expose it.
//! - The terminal log keeps printing while serving, so the two views agree.

mod actions;
pub use actions::{parse_address, parse_coins};
mod assets;
mod explorer;
pub mod http;
mod index;
pub use http::Access;
mod contract_api;
mod json;
mod media;
pub use media::Settings as MediaSettings;
mod rpc;
mod snapshots;
mod spaces;
mod state;
mod store;
mod streams;

use crate::devnet::emit;
use crate::Result;
use http::{Refused, Request};
use json::Obj;
use qwill_chain::{Config, Devnet};
use state::Node;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::spawn;
use std::time::{Duration, Instant};

// ── Settings ────────────────────────────────────────────────────────────
/// Port used when `--port` is not given.
pub const DEFAULT_PORT: u16 = 7878;
/// Most browser connections at once (each takes a thread).
const MAX_CONNECTIONS: usize = 64;
/// Most connections from one visitor at once (an IPv4 address or an IPv6
/// /64), so one client cannot take every thread (QW-16). Not applied behind
/// a trusted proxy, where every connection comes from the proxy: the proxy
/// must limit per client itself.
const MAX_PER_VISITOR: usize = 8;
/// Most `/api/events` streams at once. Each holds a thread for as long as
/// the page is open, so they get at most half of the threads.
const MAX_EVENT_STREAMS: usize = MAX_CONNECTIONS / 2;
/// How often an idle event stream says it is still alive.
const HEARTBEAT: Duration = Duration::from_secs(15);
/// How long a write to a browser may take before we give up on it.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Options {
    pub port: u16,
    pub pace_ms: u64,
    /// Slots to play on its own before waiting (`None` = keep going).
    pub limit: Option<u64>,
    pub quiet: bool,
    /// Keep the chain in this directory and pick up where it left off.
    pub data: Option<std::path::PathBuf>,
    /// Slots between snapshots (`None`: `snapshots::EVERY`).
    pub snapshot_every: Option<u64>,
    /// The address to listen on: 127.0.0.1 unless told otherwise.
    pub listen: std::net::IpAddr,
    /// Who else may reach the node (`--public` and friends).
    pub access: http::Access,
    /// Where media files go (`--ipfs`, `--ipfs-keep`).
    pub media: media::Settings,
}

/// Work for the node thread.
type Job = Box<dyn FnOnce(&mut Node) + Send>;

struct Shared {
    jobs: mpsc::Sender<Job>,
    /// The node's version, published after every change (see `events`).
    version: Mutex<u64>,
    changed: Condvar,
    port: u16,
    connections: AtomicUsize,
    /// Open connections per visitor (see `MAX_PER_VISITOR`).
    per_visitor: Mutex<std::collections::HashMap<std::net::IpAddr, usize>>,
    /// Open event streams (see `MAX_EVENT_STREAMS`).
    event_streams: AtomicUsize,
    /// The media store, used by connection threads directly (`media.rs`).
    media: media::Store,
}

impl Shared {
    /// Runs `job` on the node thread and waits for its answer. `None` if the
    /// node thread has stopped.
    fn ask<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Node) -> T + Send + 'static,
    ) -> Option<T> {
        let (reply, answer) = mpsc::channel();
        let job: Job = Box::new(move |node| {
            let result = job(node);
            // Into the journal BEFORE the answer goes out, so nothing is
            // ever reported as queued that a crash could forget.
            persist_or_stop(node, false);
            let _ = reply.send(result);
        });
        self.jobs.send(job).ok()?;
        answer.recv().ok()
    }

    fn version(&self) -> MutexGuard<'_, u64> {
        self.version.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, version: u64) {
        *self.version() = version;
        self.changed.notify_all();
    }
}

pub fn serve(config: &Config, options: Options) -> Result<ExitCode> {
    http::set_access(options.access.clone());
    let options_public_url = options.access.public.then(|| {
        options
            .access
            .public_url
            .clone()
            .unwrap_or_else(|| format!("http://{}:{}", options.listen, options.port))
    });
    let listener = TcpListener::bind((options.listen, options.port)).map_err(|e| {
        format!(
            "could not listen on {}:{} ({e}); try `--port 0` to pick a free port",
            options.listen, options.port
        )
    })?;
    let port = listener.local_addr()?.port();

    let media = media::Store::open(options.data.as_deref(), &options.media)?;
    let (jobs, queue) = mpsc::channel::<Job>();
    let shared = Arc::new(Shared {
        media,
        jobs,
        version: Mutex::new(0),
        changed: Condvar::new(),
        port,
        connections: AtomicUsize::new(0),
        per_visitor: Mutex::new(std::collections::HashMap::new()),
        event_streams: AtomicUsize::new(0),
    });

    // The node is built on its own thread, because that thread keeps it for good.
    let (started, banner) = mpsc::channel::<std::result::Result<String, String>>();
    let (config_copy, publisher) = (config.clone(), Arc::clone(&shared));
    spawn(move || run_node(&config_copy, &options, &queue, &publisher, &started));
    let banner = banner.recv().map_err(|_| "the node thread stopped")??;

    // The banner comes first, then the address to open (tests read this line).
    emit(&banner);
    emit(&format!("qwill devnet: open http://127.0.0.1:{port}\n"));
    if let Some(public) = &options_public_url {
        emit(&format!(
            "qwill devnet: public at {public} (signs for nobody)\n"
        ));
    }

    let limit_visitors = !http::access().trust_proxy;
    for stream in listener.incoming().flatten() {
        let visitor = stream
            .peer_addr()
            .ok()
            .map(|a| state::visitor(a.ip()))
            // The machine itself is the operator's own browser.
            .filter(|ip| limit_visitors && !ip.is_loopback());
        if let Some(who) = visitor {
            let mut open = shared
                .per_visitor
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let count = open.entry(who).or_default();
            if *count >= MAX_PER_VISITOR {
                continue; // drop it: this visitor has enough open already
            }
            *count += 1;
        }
        let release = move |shared: &Shared| {
            if let Some(who) = visitor {
                let mut open = shared
                    .per_visitor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(count) = open.get_mut(&who) {
                    *count -= 1;
                    if *count == 0 {
                        open.remove(&who);
                    }
                }
            }
        };
        if shared.connections.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            shared.connections.fetch_sub(1, Ordering::SeqCst);
            release(&shared);
            continue; // drop it: the browser will retry
        }
        let shared = Arc::clone(&shared);
        spawn(move || {
            connection(stream, &shared);
            shared.connections.fetch_sub(1, Ordering::SeqCst);
            release(&shared);
        });
    }
    Ok(ExitCode::SUCCESS)
}

// ── The node thread ─────────────────────────────────────────────────────
/// Owns the chain: plays slots on the clock and runs jobs as they arrive.
fn run_node(
    config: &Config,
    options: &Options,
    queue: &mpsc::Receiver<Job>,
    shared: &Shared,
    started: &mpsc::Sender<std::result::Result<String, String>>,
) {
    let fail = |message: String| {
        let _ = started.send(Err(message));
    };
    // A public node's own keys come from a secret kept with its journal.
    let mut config = config.clone();
    if options.access.public {
        let Some(dir) = &options.data else {
            return fail(
                "--public needs --data: a public chain must survive a restart".to_string(),
            );
        };
        match store::secret(dir, true) {
            Ok(secret) => config.secret = secret,
            Err(e) => return fail(e),
        }
    }
    let config = &config;
    // With `--data`, the journal decides the config and is replayed first.
    let (config, opened) = match &options.data {
        Some(dir) => match store::Store::open(dir, config) {
            Ok(opened) => (opened.config.clone(), Some(opened)),
            Err(e) => return fail(e),
        },
        None => (config.clone(), None),
    };
    // With `--data`, the newest save (if it fits the journal) spares
    // replaying everything before it (see `snapshots.rs`).
    let mut resumed = None;
    let mut save_note = None;
    if let (Some(dir), Some(opened)) = (&options.data, &opened) {
        match snapshots::load(dir, &config, &opened.inputs) {
            Ok(found) => resumed = found,
            Err(why) => {
                save_note = Some(format!(
                    "qwill devnet: not starting from {} ({why}); replaying the whole journal\n",
                    dir.join(snapshots::FILE).display()
                ));
            }
        }
    }
    let (net, explorer, skip) = match resumed {
        Some((net, explorer, saved)) => (net, Some(explorer), Some(saved)),
        None => match Devnet::new(&config) {
            Ok(net) => (net, None, None),
            Err(e) => return fail(e.to_string()),
        },
    };
    let mut node = Node::new(net, options.quiet, options.pace_ms, options.limit);
    node.save_every = options.snapshot_every.unwrap_or(snapshots::EVERY);
    // With `--data`, the explorer's index lives next to the journal.
    match (explorer, &options.data) {
        (Some(explorer), _) => node.explorer = explorer,
        (None, Some(dir)) => match explorer::Explorer::open(Some(dir)) {
            Ok(explorer) => node.explorer = explorer,
            Err(e) => return fail(e),
        },
        (None, None) => {}
    }
    let mut banner = node.banner(&config);
    banner.push_str(save_note.as_deref().unwrap_or(""));
    if let Some(opened) = opened {
        let began = Instant::now();
        let from = match &skip {
            Some(saved) => {
                node.resumed_from(saved);
                saved.inputs as usize
            }
            None => 0,
        };
        let slots = match node.replay(&opened.inputs[from..]) {
            Ok(slots) => slots,
            Err(e) => return fail(e),
        };
        if let Some(saved) = &skip {
            banner.push_str(&format!(
                "qwill devnet: started from the snapshot at slot {}\n",
                saved.slot
            ));
        }
        let path = opened.store.path().display().to_string();
        node.store = Some(opened.store);
        if let Some(theirs) = opened.overridden {
            banner.push_str(&format!(
                "qwill devnet: {path} was made with different settings, so those are used:\n  {theirs}\n"
            ));
        }
        banner.push_str(&format!(
            "qwill devnet: keeping the chain in {path} ({slots} slots replayed in {:.1} s)\n",
            began.elapsed().as_secs_f64()
        ));
    }
    let _ = started.send(Ok(banner));
    shared.publish(node.version);

    let mut printing = true;
    let mut next_slot = Instant::now() + Duration::from_millis(node.pace_ms);
    loop {
        let wait = next_slot.saturating_duration_since(Instant::now());
        let stepped = match queue.recv_timeout(wait) {
            Ok(job) => {
                job(&mut node);
                false
            }
            Err(RecvTimeoutError::Timeout) => {
                let play = node.should_play();
                if play {
                    node.step();
                }
                next_slot = Instant::now() + Duration::from_millis(node.pace_ms);
                play
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        persist_or_stop(&mut node, stepped);
        if stepped {
            node.maybe_save();
        }
        shared.publish(node.version);
        for line in node.take_outbox() {
            if printing && !emit(&line) {
                printing = false; // stdout is gone; keep serving quietly
            }
        }
    }
}

/// Writes the journal, or stops the process: a node that cannot keep its
/// journal must not keep accepting work it would forget (see `store.rs`).
fn persist_or_stop(node: &mut Node, sync: bool) {
    if let Err(e) = node.persist(sync) {
        emit(&format!("qwill devnet: STOPPING: {e}\n"));
        std::process::exit(1);
    }
}

// ── One browser connection ──────────────────────────────────────────────
fn connection(mut stream: TcpStream, shared: &Shared) {
    // Failing to set a timeout only means a stuck client lingers longer.
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let request = match http::read_request(&stream, shared.port) {
        Ok(request) => request,
        Err(Refused::Bad(why)) => {
            let _ = http::respond(&mut stream, 400, "text/plain", why.as_bytes());
            return;
        }
        Err(Refused::Forbidden(why)) => {
            let _ = http::respond(&mut stream, 403, "text/plain", why.as_bytes());
            return;
        }
    };
    // A write error just means the browser went away.
    let _ = route(&mut stream, shared, &request);
}

fn route(stream: &mut TcpStream, shared: &Shared, request: &Request) -> std::io::Result<()> {
    http::answer_cors(request.cors.clone());
    if request.method == "OPTIONS" && request.cors.is_some() {
        // A browser asking first whether an allowed site may call us.
        return http::respond_with(
            stream,
            204,
            "text/plain",
            b"",
            &http::app_csp(),
            &[
                ("Access-Control-Allow-Methods", "GET, POST"),
                ("Access-Control-Allow-Headers", "Content-Type"),
                ("Access-Control-Max-Age", "600"),
            ],
        );
    }
    if request.method != "GET" && request.method != "POST" {
        return http::respond(stream, 405, "text/plain", b"GET or POST only");
    }
    let json = "application/json";
    let stopped =
        |stream: &mut TcpStream| http::respond(stream, 500, "text/plain", b"the node has stopped");
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/api/state") => match shared.ask(|node| node.snapshot()) {
            Some(body) => http::respond(stream, 200, json, body.as_bytes()),
            None => stopped(stream),
        },
        ("GET", "/api/events") => events(stream, shared),
        ("GET", "/api/snapshot") => match shared.ask(|node| node.served_snapshot()) {
            Some(bytes) => http::respond_with(
                stream,
                200,
                "application/octet-stream",
                &bytes,
                &http::app_csp(),
                &[(
                    "Content-Disposition",
                    "attachment; filename=\"qwill.snapshot\"",
                )],
            ),
            None => stopped(stream),
        },
        ("POST", "/rpc") => {
            let (body, client) = (request.body.clone(), request.client);
            match shared.ask(move |node| rpc::handle(node, &body, client)) {
                Some(answer) => http::respond(stream, 200, json, answer.as_bytes()),
                None => stopped(stream),
            }
        }
        ("POST", "/api/media/upload") => media::upload(stream, &shared.media, request, |cid| {
            shared.ask(move |node| media::known(node, &cid))
        }),
        ("GET", path) if path.starts_with("/media/") => {
            media::serve(stream, &shared.media, request, |cid| {
                shared.ask(move |node| media::known(node, &cid))
            })
        }
        (_, path) if path.starts_with("/api/") => {
            let request = request.clone();
            match shared.ask(move |node| actions::handle(node, &request)) {
                Some(Some(Ok(body))) => http::respond(stream, 200, json, body.as_bytes()),
                Some(Some(Err(message))) => {
                    let body = Obj::new().flag("ok", false).str("error", &message).finish();
                    http::respond(stream, 400, json, body.as_bytes())
                }
                Some(None) => http::respond(stream, 404, "text/plain", b"no such call"),
                None => stopped(stream),
            }
        }
        ("GET", path) if path.starts_with("/spaces/") => {
            let request = request.clone();
            match shared.ask(move |node| spaces::serve(node, &request)) {
                Some(served) => served.send(stream),
                None => stopped(stream),
            }
        }
        ("GET", path) => match assets::find(path) {
            Some((kind, bytes)) => http::respond(stream, 200, kind, bytes),
            None => http::respond(stream, 404, "text/plain", b"not found"),
        },
        _ => http::respond(stream, 405, "text/plain", b"GET only"),
    }
}

/// Server-sent events: a ping whenever the node's version changes.
fn events(stream: &mut TcpStream, shared: &Shared) -> std::io::Result<()> {
    if shared.event_streams.fetch_add(1, Ordering::SeqCst) >= MAX_EVENT_STREAMS {
        shared.event_streams.fetch_sub(1, Ordering::SeqCst);
        // The page falls back to polling the snapshot.
        return http::respond(
            stream,
            503,
            "text/plain",
            b"too many event streams; try again later",
        );
    }
    let result = stream_events(stream, shared);
    shared.event_streams.fetch_sub(1, Ordering::SeqCst);
    result
}

fn stream_events(stream: &mut TcpStream, shared: &Shared) -> std::io::Result<()> {
    http::start_event_stream(stream)?;
    let mut seen = 0;
    loop {
        let version = {
            let guard = shared.version();
            let (guard, _) = shared
                .changed
                .wait_timeout_while(guard, HEARTBEAT, |version| *version == seen)
                .unwrap_or_else(PoisonError::into_inner);
            *guard
        };
        if version == seen {
            stream.write_all(b": still here\n\n")?;
        } else {
            seen = version;
            write!(stream, "event: tick\ndata: {version}\n\n")?;
        }
        stream.flush()?;
    }
}
