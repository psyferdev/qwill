//! One account, one vote: however many nodes, keys or copies an account has,
//! the chain counts it once, and a vote cannot be borrowed by another account.
//!
//! Dev notes:
//! - These use real validators (real ML-DSA identity keys, real one-time vote
//!   keys), so they run the same code as the devnet.
//! - What this does NOT prove: that one PERSON holds one account. Nothing
//!   on-chain knows who anyone is; a person can make many accounts, each with
//!   its own bond. One account, one vote is the rule the chain can enforce.

use qwill_chain::{
    address_of, build_announcement, vote_message, Behavior, Block, Chain, ChainId, Error, Network,
    Validator, Vote, VoteKeys,
};
use qwill_contracts::Address;
use qwill_crypto::schemes::ml_dsa::DEFAULT_BACKEND;
use qwill_crypto::Signer;
use qwill_votes::{MemoryStore, PublicKey, VoteKey};

/// 2^4 = 16 slots per vote key: plenty for a few slots.
const HEIGHT: u8 = 4;

/// Four validators (quorum is 3) and a chain started with them.
fn validator_set() -> (Chain, Vec<Validator>) {
    let mut validators = Vec::new();
    let mut genesis = Vec::new();
    for (i, name) in ["alice", "bob", "carol", "dave"].iter().enumerate() {
        let seed = [i as u8 + 1; 32];
        let (validator, first) =
            Validator::new(name, &seed, HEIGHT, Behavior::Steady, Network::Testnet).unwrap();
        validators.push(validator);
        genesis.push(first);
    }
    (Chain::new(&genesis).unwrap(), validators)
}

/// The block the chain wants at its next slot (empty), and its id.
fn next_block(chain: &Chain) -> (Block, [u8; 32]) {
    let slot = chain.next_slot();
    let block = Block {
        slot,
        parent: chain.head(),
        proposer: chain.leader(slot).unwrap(),
        time_ms: chain.head_time_ms() + 4_000,
        state_root: chain.state_root(),
        last_commit: chain.head_votes().to_vec(),
        txs: Vec::new(),
    };
    let id = block.hash();
    (block, id)
}

fn vote(validator: &mut Validator, block: &Block, id: &[u8; 32]) -> Vote {
    validator
        .vote(block.slot, id)
        .expect("a steady validator votes")
}

// ── The message ─────────────────────────────────────────────────────────

#[test]
fn a_vote_names_its_voter() {
    let (alice, bob) = (Address([1; 20]), Address([2; 20]));
    let block = [9; 32];
    assert_ne!(vote_message(alice, 5, &block), vote_message(bob, 5, &block));
    assert_eq!(
        vote_message(alice, 5, &block),
        vote_message(alice, 5, &block)
    );
}

#[test]
fn a_copied_vote_does_not_count_for_someone_else() {
    let (mut chain, mut v) = validator_set();
    let (block, id) = next_block(&chain);
    let alices = vote(&mut v[0], &block, &id);
    let bobs = vote(&mut v[1], &block, &id);
    // Dave has not voted; his name is put on a copy of alice's signature.
    let copy = Vote {
        voter: v[3].address,
        ..alices.clone()
    };

    // 2 real votes + 1 copy: the copy is refused, so 2 of the 3 needed.
    let result = chain.finalize(&block, &[alices, bobs, copy]);
    assert_eq!(result.unwrap_err(), Error::NoQuorum { have: 2, need: 3 });
}

// ── Counting ────────────────────────────────────────────────────────────

#[test]
fn the_same_vote_twice_counts_once() {
    let (mut chain, mut v) = validator_set();
    let (block, id) = next_block(&chain);
    let votes: Vec<Vote> = (0..3).map(|i| vote(&mut v[i], &block, &id)).collect();
    let again = votes[2].clone();
    let all = [votes, vec![again]].concat();

    let done = chain.finalize(&block, &all).unwrap();
    assert_eq!(done.voters.len(), 3);
    assert_eq!(done.bad_votes, 1);
}

// ── Nodes ───────────────────────────────────────────────────────────────

#[test]
fn two_nodes_of_one_account_are_one_validator() {
    // Two nodes started from the same identity are the same account, each
    // with a vote key of its own.
    let seed = [4; 32];
    let (node_one, first_one) =
        Validator::new("dave-1", &seed, HEIGHT, Behavior::Steady, Network::Testnet).unwrap();
    let (node_two, first_two) =
        Validator::new("dave-2", &seed, HEIGHT, Behavior::Steady, Network::Testnet).unwrap();
    assert_eq!(node_one.address, node_two.address);

    // Both cannot be validators: the second key is "announcement 1" again.
    let mut genesis = Vec::new();
    for (i, name) in ["alice", "bob", "carol"].iter().enumerate() {
        let seed = [i as u8 + 1; 32];
        genesis.push(
            Validator::new(name, &seed, HEIGHT, Behavior::Steady, Network::Testnet)
                .unwrap()
                .1,
        );
    }
    genesis.push(first_one);
    genesis.push(first_two);
    assert!(matches!(
        Chain::new(&genesis),
        Err(Error::BadSequence {
            expected: 2,
            got: 1
        })
    ));
}

// ── Keys ────────────────────────────────────────────────────────────────

struct Account {
    identity: Box<dyn Signer>,
    address: Address,
}

impl Account {
    fn new(seed: u8) -> Self {
        let identity = DEFAULT_BACKEND.generate_from_seed(&[seed; 32]).unwrap();
        let address = address_of(DEFAULT_BACKEND.id(), &identity.public_key());
        Self { identity, address }
    }

    fn announce(&mut self, key: &PublicKey) -> Vec<u8> {
        build_announcement(
            ChainId::founding(Network::Testnet),
            DEFAULT_BACKEND,
            &mut *self.identity,
            1,
            0,
            key,
        )
        .unwrap()
    }
}

fn fresh_key() -> PublicKey {
    VoteKey::generate(HEIGHT, MemoryStore::default()).unwrap().1
}

#[test]
fn a_vote_key_cannot_belong_to_two_accounts() {
    let (mut alice, mut bob) = (Account::new(1), Account::new(2));
    let shared = fresh_key();

    let mut registry = VoteKeys::default();
    registry
        .announce_genesis(Network::Testnet, &alice.announce(&shared))
        .unwrap();

    // Bob tries to register alice's public key as his own.
    let copied = bob.announce(&shared);
    assert_eq!(
        registry
            .announce_genesis(Network::Testnet, &copied)
            .unwrap_err(),
        Error::VoteKeyTaken(alice.address)
    );
    assert_eq!(registry.validators_at(0), vec![alice.address]);

    // His own key is fine.
    registry
        .announce_genesis(Network::Testnet, &bob.announce(&fresh_key()))
        .unwrap();
    assert_eq!(registry.validators_at(0).len(), 2);
}

#[test]
fn an_account_may_announce_its_own_key_again() {
    // Refusing "a key another account holds" must not trip on the account's
    // own keys.
    let mut alice = Account::new(1);
    let key = fresh_key();
    let mut registry = VoteKeys::default();
    registry
        .announce_genesis(Network::Testnet, &alice.announce(&key))
        .unwrap();

    let chain = ChainId::new(Network::Testnet, [7; 32]);
    let again =
        build_announcement(chain, DEFAULT_BACKEND, &mut *alice.identity, 2, 10, &key).unwrap();
    registry.announce(chain, 0, &again).unwrap();
}
