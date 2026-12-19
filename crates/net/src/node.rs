//! A node on the network: sockets and threads around an `Engine`.
//!
//! ```text
//!   listener thread ─ accept ─┐
//!   dialer thread ── connect ─┼─ handshake ─ reader thread ─► inbox ─► core (Engine)
//!                             └─────────────── writer thread ◄─ frames ◄┘
//! ```
//!
//! Dev notes:
//! - **One thread owns the chain** (the core loop): sockets only pass
//!   messages in and frames out through channels, so nothing is locked.
//! - **Finding peers:** start from `--peer` addresses, then ask every new
//!   peer `GetPeers` and remember the addresses nodes say they listen on
//!   (`Status.listen`). The dialer keeps up to `max_peers` connections.
//! - One connection per node: a second one to a node already connected (or
//!   to ourselves) is dropped after the handshake shows who it is.
//! - A peer that sends something unreadable is disconnected. There is no
//!   scoring or banning yet.

use crate::engine::{Engine, Output};
use crate::handshake::{accept, connect, HANDSHAKE_TIMEOUT};
use crate::identity::{NodeId, NodeKey};
use crate::message::{Certified, Message, MAX_PEERS_PER_ANSWER};
use qwill_chain::{ChainId, Finalized};
use std::collections::{BTreeMap, HashMap};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// A peer to dial: `HOST:PORT`, or `ID@HOST:PORT` to insist on who answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerAddr {
    pub id: Option<NodeId>,
    pub addr: String,
}

impl PeerAddr {
    pub fn parse(text: &str) -> Option<Self> {
        let (id, addr) = match text.split_once('@') {
            Some((id, addr)) => (Some(NodeId::parse(id)?), addr),
            None => (None, text),
        };
        addr.rsplit_once(':')?.1.parse::<u16>().ok()?;
        Some(Self {
            id,
            addr: addr.to_string(),
        })
    }
}

pub struct Config {
    pub key: NodeKey,
    /// Where to take connections, if anywhere.
    pub listen: Option<SocketAddr>,
    /// What to tell others to dial (`HOST:PORT`); empty: nothing.
    pub advertise: String,
    pub peers: Vec<PeerAddr>,
    pub max_peers: usize,
}

/// What the core loop hears.
enum Event {
    Up {
        conn: u64,
        peer: NodeId,
        out: Sender<Vec<u8>>,
        dialed: Option<String>,
    },
    Message(u64, Message),
    Down(u64),
}

struct Conn {
    peer: NodeId,
    out: Sender<Vec<u8>>,
    /// Whether this side dialed.
    dialed: bool,
}

/// Something the caller can ask of a running node.
pub struct Handle {
    pub stop: Arc<AtomicBool>,
    /// How many peers are connected right now.
    pub peers: Arc<AtomicU64>,
}

/// Runs a node until `handle.stop` is set. `now_ms` is the clock;
/// `on_final` hears every block that becomes final here, in order, and
/// `on_tick` gets the engine after every tick (to save state).
pub fn run(
    mut engine: Engine,
    config: Config,
    handle: &Handle,
    now_ms: impl Fn() -> u64,
    mut on_final: impl FnMut(&Certified, &Finalized),
    mut on_tick: impl FnMut(&Engine),
) -> std::io::Result<()> {
    let chain = engine.chain.chain_id();
    let me = config.key.id();
    let key = Arc::new(Mutex::new(config.key));
    let (inbox, events) = mpsc::channel::<Event>();
    let next_conn = Arc::new(AtomicU64::new(1));
    // Addresses we know, and the node id there if we know it.
    let known: Arc<Mutex<BTreeMap<String, Option<NodeId>>>> = Arc::new(Mutex::new(
        config
            .peers
            .iter()
            .map(|p| (p.addr.clone(), p.id))
            .collect(),
    ));
    // Addresses with a connection open (or being opened).
    let busy: Arc<Mutex<BTreeMap<String, ()>>> = Arc::default();
    // Nodes connected (by id), so their other addresses are not dialed.
    let connected: Arc<Mutex<std::collections::HashSet<NodeId>>> = Arc::default();

    if let Some(addr) = config.listen {
        let listener = TcpListener::bind(addr)?;
        let (key, inbox, next_conn, stop) = (
            key.clone(),
            inbox.clone(),
            next_conn.clone(),
            handle.stop.clone(),
        );
        listener.set_nonblocking(true)?;
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let (key, inbox, next_conn) =
                            (key.clone(), inbox.clone(), next_conn.clone());
                        thread::spawn(move || {
                            open(stream, None, None, &key, chain, &inbox, &next_conn, false)
                        });
                    }
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        });
    }

    {
        let (key, inbox, next_conn, stop, known, busy, peers, connected) = (
            key.clone(),
            inbox.clone(),
            next_conn.clone(),
            handle.stop.clone(),
            known.clone(),
            busy.clone(),
            handle.peers.clone(),
            connected.clone(),
        );
        let advertise = config.advertise.clone();
        let max = config.max_peers.max(1);
        let tick = Duration::from_millis((engine.slot_ms() / 2).clamp(200, 2_000));
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let targets: Vec<(String, Option<NodeId>)> = {
                    let known = known.lock().expect("known");
                    let busy = busy.lock().expect("busy");
                    let connected = connected.lock().expect("connected");
                    known
                        .iter()
                        .filter(|(addr, id)| {
                            !busy.contains_key(*addr)
                                && **addr != advertise
                                && **id != Some(me)
                                && !id.is_some_and(|id| connected.contains(&id))
                        })
                        .map(|(a, i)| (a.clone(), *i))
                        .collect()
                };
                for (addr, id) in targets {
                    if peers.load(Ordering::Relaxed) as usize >= max {
                        break;
                    }
                    let Some(sock) = addr.to_socket_addrs().ok().and_then(|mut a| a.next()) else {
                        continue;
                    };
                    let Ok(stream) = TcpStream::connect_timeout(&sock, Duration::from_secs(3))
                    else {
                        continue;
                    };
                    busy.lock().expect("busy").insert(addr.clone(), ());
                    let (key, inbox, next_conn, busy) =
                        (key.clone(), inbox.clone(), next_conn.clone(), busy.clone());
                    thread::spawn(move || {
                        if !open(
                            stream,
                            id,
                            Some(addr.clone()),
                            &key,
                            chain,
                            &inbox,
                            &next_conn,
                            true,
                        ) {
                            busy.lock().expect("busy").remove(&addr);
                        }
                    });
                }
                thread::sleep(tick);
            }
        });
    }
    drop(inbox);

    // ── The core loop ───────────────────────────────────────────────────
    let mut conns: HashMap<u64, Conn> = HashMap::new();
    let mut dialed_by: HashMap<u64, String> = HashMap::new();
    let tick_every = Duration::from_millis((engine.slot_ms() / 4).clamp(20, 1_000));
    let mut last_tick = std::time::Instant::now() - tick_every;
    let mut ticks = 0u64;
    while !handle.stop.load(Ordering::Relaxed) {
        let wait = tick_every.saturating_sub(last_tick.elapsed());
        match events.recv_timeout(wait) {
            Ok(Event::Up {
                conn,
                peer,
                out,
                dialed,
            }) => {
                // Two nodes that dial each other at once end up with two
                // connections. Both sides keep the one the lower id dialed,
                // so they keep the same one.
                let ours = dialed.is_some();
                let keep_new = (me < peer) == ours;
                let twin = conns
                    .iter()
                    .find(|(_, c)| c.peer == peer)
                    .map(|(id, c)| (*id, c.dialed));
                if peer == me || twin.is_some_and(|(_, d)| d == ours || !keep_new) {
                    if let Some(addr) = &dialed {
                        // Remember who is there, so it is not dialed again.
                        known
                            .lock()
                            .expect("known")
                            .insert(addr.clone(), Some(peer));
                        busy.lock().expect("busy").remove(addr);
                    }
                    continue; // dropping `out` closes it
                }
                if let Some((old, _)) = twin {
                    conns.remove(&old); // closes it; its Down is ignored
                    if let Some(addr) = dialed_by.remove(&old) {
                        busy.lock().expect("busy").remove(&addr);
                    }
                }
                connected.lock().expect("connected").insert(peer);
                if let Some(addr) = dialed {
                    known
                        .lock()
                        .expect("known")
                        .insert(addr.clone(), Some(peer));
                    dialed_by.insert(conn, addr);
                }
                let _ = out.send(engine.status().encode());
                let _ = out.send(Message::GetPeers.encode());
                conns.insert(
                    conn,
                    Conn {
                        peer,
                        out,
                        dialed: ours,
                    },
                );
                handle.peers.store(conns.len() as u64, Ordering::Relaxed);
            }
            Ok(Event::Down(conn)) => {
                if let Some(gone) = conns.remove(&conn) {
                    if !conns.values().any(|c| c.peer == gone.peer) {
                        connected.lock().expect("connected").remove(&gone.peer);
                    }
                }
                if let Some(addr) = dialed_by.remove(&conn) {
                    busy.lock().expect("busy").remove(&addr);
                }
                handle.peers.store(conns.len() as u64, Ordering::Relaxed);
            }
            Ok(Event::Message(conn, message)) => {
                let Some(peer) = conns.get(&conn).map(|c| c.peer) else {
                    continue;
                };
                match &message {
                    Message::GetPeers => {
                        let list: Vec<(NodeId, String)> = known
                            .lock()
                            .expect("known")
                            .iter()
                            .filter_map(|(addr, id)| id.map(|id| (id, addr.clone())))
                            .filter(|(id, _)| *id != peer)
                            .take(MAX_PEERS_PER_ANSWER)
                            .collect();
                        send(&conns, conn, &Message::Peers(list));
                        continue;
                    }
                    Message::Peers(list) => {
                        let mut known = known.lock().expect("known");
                        for (id, addr) in list {
                            if *id != me && known.len() < 1_000 {
                                known.entry(addr.clone()).or_insert(Some(*id));
                            }
                        }
                        continue;
                    }
                    Message::Ping(n) => {
                        send(&conns, conn, &Message::Pong(*n));
                        continue;
                    }
                    Message::Status { listen, .. } if PeerAddr::parse(listen).is_some() => {
                        let mut known = known.lock().expect("known");
                        if known.len() < 1_000 {
                            known.insert(listen.clone(), Some(peer));
                        }
                    }
                    _ => {}
                }
                let out = engine.handle(message, now_ms());
                deliver(&conns, conn, out, &mut on_final);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if last_tick.elapsed() >= tick_every {
            last_tick = std::time::Instant::now();
            ticks += 1;
            // Ask around for peers now and then while short of them.
            if ticks.is_multiple_of(8) && conns.len() < config.max_peers {
                let ask = Message::GetPeers.encode();
                for c in conns.values() {
                    let _ = c.out.send(ask.clone());
                }
            }
            let out = engine.tick(now_ms());
            deliver(&conns, 0, out, &mut on_final);
            on_tick(&engine);
        }
    }
    Ok(())
}

fn send(conns: &HashMap<u64, Conn>, to: u64, message: &Message) {
    if let Some(c) = conns.get(&to) {
        let _ = c.out.send(message.encode());
    }
}

fn deliver(
    conns: &HashMap<u64, Conn>,
    from: u64,
    out: Output,
    on_final: &mut impl FnMut(&Certified, &Finalized),
) {
    for m in &out.broadcast {
        let bytes = m.encode();
        for (id, c) in conns {
            if *id != from {
                let _ = c.out.send(bytes.clone());
            }
        }
    }
    for m in &out.reply {
        send(conns, from, m);
    }
    for (certified, done) in &out.finalized {
        on_final(certified, done);
    }
}

/// Runs the handshake on a new connection and, if it works, starts its
/// reader and writer. Returns whether it got that far.
#[allow(clippy::too_many_arguments)]
fn open(
    stream: TcpStream,
    expect: Option<NodeId>,
    dialed: Option<String>,
    key: &Mutex<NodeKey>,
    chain: ChainId,
    inbox: &Sender<Event>,
    next_conn: &AtomicU64,
    dialer: bool,
) -> bool {
    let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let Ok(reading) = stream.try_clone() else {
        return false;
    };
    // Each handshake signs with its own handle on the key: one connection
    // waiting on a slow peer must not hold up the others.
    let Ok(mut key) = key.lock().expect("node key").fork() else {
        return false;
    };
    let shaken = {
        if dialer {
            connect(reading, stream, &mut key, chain, expect)
        } else {
            accept(reading, stream, &mut key, chain)
        }
    };
    let Ok(hs) = shaken else {
        return false;
    };
    let conn = next_conn.fetch_add(1, Ordering::Relaxed);
    let (out, frames): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = mpsc::channel();
    if inbox
        .send(Event::Up {
            conn,
            peer: hs.peer,
            out,
            dialed,
        })
        .is_err()
    {
        return false;
    }
    // After the handshake: no read timeout (a quiet peer is fine), a write
    // timeout so a stuck one cannot hold its writer forever.
    let _ = hs.reader.inner().set_read_timeout(None);
    let mut writer = hs.writer;
    thread::spawn(move || {
        for frame in frames {
            if writer.write_frame(&frame).is_err() {
                break;
            }
        }
        let _ = writer.inner().shutdown(std::net::Shutdown::Both);
    });
    let inbox = inbox.clone();
    let mut reader = hs.reader;
    thread::spawn(move || {
        while let Ok(frame) = reader.read_frame() {
            match Message::decode(&frame) {
                Ok(message) => {
                    if inbox.send(Event::Message(conn, message)).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = reader.inner().shutdown(std::net::Shutdown::Both);
        let _ = inbox.send(Event::Down(conn));
    });
    true
}
