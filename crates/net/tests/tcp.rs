//! Four validators on four TCP ports, one process: they find each other
//! through one bootstrap address and agree on every block.

use qwill_chain::{Behavior, Network, Validator};
use qwill_net::engine::Engine;
use qwill_net::node::{run, Config, Handle, PeerAddr};
use qwill_net::NodeKey;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One node's final blocks: slot and id.
type Chain = Vec<(u64, [u8; 32])>;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
fn validators_on_separate_ports_finalize_together() {
    const SLOT: u64 = 400;
    let made: Vec<_> = (0..4)
        .map(|i| {
            Validator::new(
                ["alice", "bob", "carol", "dave"][i],
                &[i as u8 + 1; 32],
                6,
                Behavior::Steady,
                Network::Testnet,
            )
            .unwrap()
        })
        .collect();
    let founders: Vec<Vec<u8>> = made.iter().map(|(_, a)| a.clone()).collect();
    let ports: Vec<u16> = (0..4).map(|_| free_port()).collect();
    let start = now_ms() + 500;
    let stop = Arc::new(AtomicBool::new(false));
    let heads: Arc<Mutex<Vec<Chain>>> = Arc::new(Mutex::new(vec![Vec::new(); 4]));
    let mut threads = Vec::new();
    let mut counters = Vec::new();
    for (i, (validator, _)) in made.into_iter().enumerate() {
        let chain = qwill_chain::Chain::new(&founders).unwrap();
        let listen = format!("127.0.0.1:{}", ports[i]);
        let engine = Engine::new(chain, Some(validator), start, SLOT, listen.clone());
        let config = Config {
            key: NodeKey::from_seed(&[40 + i as u8; 32]).unwrap(),
            listen: Some(listen.parse().unwrap()),
            advertise: listen,
            // Everyone knows only the first node.
            peers: if i == 0 {
                Vec::new()
            } else {
                vec![PeerAddr::parse(&format!("127.0.0.1:{}", ports[0])).unwrap()]
            },
            max_peers: 8,
        };
        let handle = Handle {
            stop: stop.clone(),
            peers: Arc::new(AtomicU64::new(0)),
        };
        counters.push(handle.peers.clone());
        let heads = heads.clone();
        threads.push(thread::spawn(move || {
            run(
                engine,
                config,
                &handle,
                now_ms,
                |c, _| heads.lock().unwrap()[i].push((c.block.slot, c.block.hash())),
                |_| {},
            )
            .unwrap();
        }));
    }
    thread::sleep(Duration::from_millis(500 + SLOT * 16));
    // Counted while everyone is still up (stopping closes connections).
    let peers: Vec<u64> = counters.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    stop.store(true, Ordering::Relaxed);
    for t in threads {
        t.join().unwrap();
    }
    let heads = heads.lock().unwrap().clone();
    let shortest = heads.iter().map(Vec::len).min().unwrap();
    assert!(
        shortest >= 8,
        "final blocks per node: {:?}",
        heads.iter().map(Vec::len).collect::<Vec<_>>()
    );
    for node in &heads[1..] {
        assert_eq!(
            node[..shortest],
            heads[0][..shortest],
            "the same blocks, in order"
        );
    }
    assert!(
        peers.iter().all(|p| *p == 3),
        "everyone found everyone: {peers:?}"
    );
}
