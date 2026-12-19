//! A whole network of engines, played in one process with a shared clock:
//! messages go to every other node, answers back to the asker.

use qwill_chain::{Behavior, Body, Chain, Coin, Network, Tx, Validator};
use qwill_net::engine::{Engine, Output};
use qwill_net::Message;

const START: u64 = 1_800_000_000_000;
const SLOT: u64 = 1_000;
const NAMES: [&str; 5] = ["alice", "bob", "carol", "dave", "erin"];

fn seed(i: usize) -> [u8; 32] {
    [i as u8 + 1; 32]
}

fn validator(i: usize) -> (Validator, Vec<u8>) {
    Validator::new(NAMES[i], &seed(i), 6, Behavior::Steady, Network::Testnet).unwrap()
}

/// `validators` founders; `followers` more nodes that only follow.
struct Net {
    nodes: Vec<Engine>,
    /// Which nodes are cut off.
    down: Vec<bool>,
    now: u64,
}

impl Net {
    fn new(validators: usize, followers: usize) -> Self {
        let made: Vec<_> = (0..validators).map(validator).collect();
        let founders: Vec<Vec<u8>> = made.iter().map(|(_, a)| a.clone()).collect();
        let mut nodes = Vec::new();
        for (v, _) in made {
            let chain = Chain::new(&founders).unwrap();
            nodes.push(Engine::new(chain, Some(v), START, SLOT, String::new()));
        }
        for _ in 0..followers {
            let chain = Chain::new(&founders).unwrap();
            nodes.push(Engine::new(chain, None, START, SLOT, String::new()));
        }
        let down = vec![false; nodes.len()];
        Self {
            nodes,
            down,
            now: START,
        }
    }

    /// Plays `slots` slots, four ticks each.
    fn play(&mut self, slots: u64) {
        for _ in 0..slots * 4 {
            self.now += SLOT / 4;
            let mut queue = Vec::new();
            for i in 0..self.nodes.len() {
                if self.down[i] {
                    continue;
                }
                let out = self.nodes[i].tick(self.now);
                self.route(i, out, &mut queue);
            }
            self.deliver(queue);
        }
    }

    fn route(&self, from: usize, out: Output, queue: &mut Vec<(usize, usize, Message)>) {
        for m in out.broadcast {
            for to in 0..self.nodes.len() {
                if to != from {
                    queue.push((to, from, m.clone()));
                }
            }
        }
        assert!(out.reply.is_empty(), "a tick answers nobody");
    }

    fn deliver(&mut self, mut queue: Vec<(usize, usize, Message)>) {
        let mut rounds = 0;
        while !queue.is_empty() && rounds < 50 {
            rounds += 1;
            let mut next = Vec::new();
            for (to, from, message) in queue {
                if self.down[to] || self.down[from] {
                    continue;
                }
                let out = self.nodes[to].handle(message, self.now);
                for m in out.broadcast {
                    for other in 0..self.nodes.len() {
                        if other != to {
                            next.push((other, to, m.clone()));
                        }
                    }
                }
                for m in out.reply {
                    next.push((from, to, m));
                }
            }
            queue = next;
        }
    }

    fn heads(&self) -> Vec<(u64, [u8; 32])> {
        self.nodes
            .iter()
            .map(|n| (n.chain.next_slot(), n.chain.head()))
            .collect()
    }
}

#[test]
fn four_validators_agree_on_every_block() {
    let mut net = Net::new(4, 0);
    net.play(12);
    let heads = net.heads();
    assert!(heads.windows(2).all(|w| w[0] == w[1]), "{heads:?}");
    let blocks = net.nodes[0].certified().len();
    assert!(blocks >= 10, "{blocks} blocks in 12 slots");
    // Every stored block carries a quorum of votes.
    for c in net.nodes[0].certified() {
        assert!(c.votes.len() >= 3);
    }
}

#[test]
fn a_silent_validator_costs_its_turns_and_catches_up() {
    let mut net = Net::new(4, 0);
    net.down[3] = true;
    net.play(16);
    let live = &net.heads()[..3];
    assert!(live.windows(2).all(|w| w[0] == w[1]), "{live:?}");
    let made = net.nodes[0].certified().len();
    assert!(
        (9..=13).contains(&made),
        "three of four leaders: {made} blocks"
    );
    assert_eq!(net.nodes[3].chain.next_slot(), 0, "it heard nothing");

    // Back: it hears a status, asks for blocks, and catches up.
    net.down[3] = false;
    net.play(6);
    let heads = net.heads();
    assert!(heads.windows(2).all(|w| w[0] == w[1]), "{heads:?}");
    assert!(
        net.nodes[0].certified().len() > made,
        "and the chain kept going"
    );
}

#[test]
fn a_follower_syncs_and_a_transaction_lands() {
    let mut net = Net::new(4, 1);
    net.play(3);
    // Alice pays the follower's... anyone: bob, through the follower's pool.
    let (mut alice, _) = validator(0);
    let bob = net.nodes[1].validator().unwrap().address;
    let chain_id = net.nodes[4].chain.chain_id();
    let nonce = net.nodes[4].chain.ledger.nonce(alice.address);
    let tx = Tx::Signed(
        alice
            .sign_tx(
                chain_id,
                nonce,
                Body::Transfer {
                    coin: Coin::Native,
                    to: bob,
                    amount: 1_234,
                },
            )
            .unwrap(),
    );
    let before = net.nodes[4].chain.ledger.balance(bob);
    let id = tx.id();
    let out = net.nodes[4].handle(Message::Tx(tx), net.now);
    assert_eq!(out.broadcast.len(), 1, "the follower passes it on");
    let mut queue = Vec::new();
    for m in out.broadcast {
        for to in 0..4 {
            queue.push((to, 4, m.clone()));
        }
    }
    net.deliver(queue);
    net.play(4);
    let landed = net.nodes[4]
        .certified()
        .iter()
        .any(|c| c.block.txs.iter().any(|t| t.id() == id));
    assert!(landed, "the transfer is in a block");
    // Rewards also go to bob, so check at least the transfer arrived.
    assert!(net.nodes[4].chain.ledger.balance(bob) >= before + 1_234);
    let heads = net.heads();
    assert!(heads.windows(2).all(|w| w[0] == w[1]), "{heads:?}");
}

#[test]
fn a_proposal_from_the_wrong_leader_or_a_bad_root_gets_no_votes() {
    let mut net = Net::new(4, 0);
    net.play(2);
    let slot = net.nodes[0].wall_slot(net.now);
    let mut block = qwill_chain::Block {
        slot,
        parent: net.nodes[0].chain.head(),
        proposer: net.nodes[0].validator().unwrap().address,
        time_ms: net.now,
        state_root: [9; 32],
        last_commit: Vec::new(),
        txs: Vec::new(),
    };
    let out = net.nodes[1].handle(Message::Proposal(block.clone()), net.now);
    assert!(out.broadcast.is_empty(), "nothing voted, nothing passed on");
    block.state_root = net.nodes[1].chain.state_root_for(slot);
    let leader = net.nodes[1].chain.leader(slot).unwrap();
    let impostor = net
        .nodes
        .iter()
        .map(|n| n.validator().unwrap().address)
        .find(|a| *a != leader)
        .unwrap();
    block.proposer = impostor;
    let out = net.nodes[1].handle(Message::Proposal(block), net.now);
    assert!(out.broadcast.is_empty());
}
