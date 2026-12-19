//! Two nodes connect, prove who they are, and talk privately.

use qwill_chain::{ChainId, Network};
use qwill_net::{accept, connect, Error, Message, NodeKey};
use std::net::{TcpListener, TcpStream};
use std::thread;

fn chain(genesis: u8) -> ChainId {
    ChainId::new(Network::Testnet, [genesis; 32])
}

fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let dialer = TcpStream::connect(addr).unwrap();
    let (answer, _) = listener.accept().unwrap();
    (dialer, answer)
}

#[test]
fn nodes_shake_hands_and_exchange_frames() {
    let (d, l) = pair();
    let mut lkey = NodeKey::from_seed(&[2; 32]).unwrap();
    let lid = lkey.id();
    let listener = thread::spawn(move || {
        let mut hs = accept(l.try_clone().unwrap(), l, &mut lkey, chain(1)).unwrap();
        let got = Message::decode(&hs.reader.read_frame().unwrap()).unwrap();
        hs.writer.write_frame(&Message::Pong(7).encode()).unwrap();
        (hs.peer, got)
    });
    let mut dkey = NodeKey::from_seed(&[1; 32]).unwrap();
    let did = dkey.id();
    let mut hs = connect(d.try_clone().unwrap(), d, &mut dkey, chain(1), Some(lid)).unwrap();
    assert_eq!(hs.peer, lid);
    hs.writer.write_frame(&Message::Ping(7).encode()).unwrap();
    let answer = Message::decode(&hs.reader.read_frame().unwrap()).unwrap();
    assert_eq!(answer, Message::Pong(7));
    let (seen, got) = listener.join().unwrap();
    assert_eq!(seen, did, "the listener knows who dialed");
    assert_eq!(got, Message::Ping(7));
}

#[test]
fn another_chain_is_turned_away() {
    let (d, l) = pair();
    let listener = thread::spawn(move || {
        let mut key = NodeKey::from_seed(&[2; 32]).unwrap();
        accept(l.try_clone().unwrap(), l, &mut key, chain(1)).err()
    });
    let mut key = NodeKey::from_seed(&[1; 32]).unwrap();
    assert!(connect(d.try_clone().unwrap(), d, &mut key, chain(9), None).is_err());
    assert!(matches!(listener.join().unwrap(), Some(Error::WrongChain)));
}

#[test]
fn a_pinned_peer_must_be_that_node() {
    let (d, l) = pair();
    let listener = thread::spawn(move || {
        let mut key = NodeKey::from_seed(&[2; 32]).unwrap();
        let _ = accept(l.try_clone().unwrap(), l, &mut key, chain(1));
    });
    let mut key = NodeKey::from_seed(&[1; 32]).unwrap();
    let someone_else = NodeKey::from_seed(&[3; 32]).unwrap().id();
    let result = connect(
        d.try_clone().unwrap(),
        d,
        &mut key,
        chain(1),
        Some(someone_else),
    );
    assert!(matches!(result, Err(Error::WrongPeer)));
    listener.join().unwrap();
}

#[test]
fn a_tampered_frame_closes_the_link() {
    // A relay that flips one bit of the first encrypted frame.
    let (d, relay_in) = pair();
    let (relay_out, l) = pair();
    thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut a, mut b) = (
            relay_in.try_clone().unwrap(),
            relay_out.try_clone().unwrap(),
        );
        thread::spawn(move || {
            let mut buf = [0u8; 65536];
            let (mut from, mut to) = (relay_out, relay_in);
            while let Ok(n) = from.read(&mut buf) {
                if n == 0 || to.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        });
        // Forward the handshake (three plain frames) as is, then flip.
        let mut sent = 0usize;
        let mut buf = [0u8; 65536];
        let mut frames = 0;
        let mut pending = Vec::new();
        while let Ok(n) = a.read(&mut buf) {
            if n == 0 {
                break;
            }
            pending.extend_from_slice(&buf[..n]);
            // Count whole frames to know when the handshake is over.
            while pending.len() >= 4 {
                let len = u32::from_be_bytes(pending[..4].try_into().unwrap()) as usize;
                if pending.len() < 4 + len {
                    break;
                }
                let mut frame: Vec<u8> = pending.drain(..4 + len).collect();
                frames += 1;
                if frames == 3 {
                    frame[10] ^= 1;
                }
                sent += frame.len();
                if b.write_all(&frame).is_err() {
                    return;
                }
            }
        }
        let _ = sent;
    });
    let listener = thread::spawn(move || {
        let mut key = NodeKey::from_seed(&[2; 32]).unwrap();
        let mut hs = accept(l.try_clone().unwrap(), l, &mut key, chain(1)).unwrap();
        hs.reader.read_frame().err()
    });
    let mut key = NodeKey::from_seed(&[1; 32]).unwrap();
    let mut hs = connect(d.try_clone().unwrap(), d, &mut key, chain(1), None).unwrap();
    hs.writer.write_frame(b"hello").unwrap();
    assert!(matches!(listener.join().unwrap(), Some(Error::BadFrame)));
}

#[test]
fn every_message_reads_back_and_garbage_does_not() {
    use qwill_chain::{Block, Vote};
    use qwill_contracts::Address;
    use qwill_net::message::Certified;
    let block = Block {
        slot: 9,
        parent: [1; 32],
        proposer: Address([2; 20]),
        time_ms: 1_700_000_000_000,
        state_root: [3; 32],
        last_commit: Vec::new(),
        txs: Vec::new(),
    };
    let vote = Vote {
        voter: Address([4; 20]),
        slot: 9,
        block: block.hash(),
        signature: vec![5; 40],
    };
    let all = [
        Message::Status {
            next_slot: 10,
            head: [6; 32],
            listen: "10.0.0.2:7880".into(),
        },
        Message::Proposal(block.clone()),
        Message::Vote(vote.clone()),
        Message::GetBlocks { from: 3, max: 64 },
        Message::Blocks(vec![Certified {
            block,
            votes: vec![vote],
        }]),
        Message::GetPeers,
        Message::Peers(vec![(
            NodeKey::from_seed(&[1; 32]).unwrap().id(),
            "10.0.0.1:7880".into(),
        )]),
        Message::Ping(1),
        Message::Pong(2),
    ];
    for m in &all {
        let bytes = m.encode();
        assert_eq!(&Message::decode(&bytes).unwrap(), m);
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(Message::decode(&longer).is_err(), "{m:?} with a byte more");
        assert!(Message::decode(&bytes[..bytes.len() - 1]).is_err() || bytes.len() == 1);
    }
    assert!(Message::decode(&[200]).is_err());
    assert!(
        Message::decode(&[5, 255, 255, 255, 255]).is_err(),
        "a huge count"
    );
}
