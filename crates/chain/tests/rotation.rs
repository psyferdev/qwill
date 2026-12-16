//! Vote keys on chain: announcing, activating, replacing, and refusing.
//!
//! These use real ML-DSA identity keys and real (small) vote keys, so they
//! run the same code paths as the devnet.

use qwill_chain::{
    address_of, build_announcement, ChainId, Error, Network, VoteKeys, MAX_KEYS_KEPT,
    MIN_ACTIVATION_DELAY,
};
use qwill_contracts::Address;
use qwill_crypto::schemes::ml_dsa::DEFAULT_BACKEND;
use qwill_crypto::{scheme_by_id, Signer};
use qwill_votes::{MemoryStore, PublicKey, VoteKey};

/// 2^4 = 16 slots per key: small enough to run past the end of one, big
/// enough that a key is still alive when its replacement goes live.
const HEIGHT: u8 = 4;
const SLOTS: u64 = 1 << HEIGHT;
const MESSAGE: &[u8] = b"the thing being voted on";
/// The chain these tests run on, once it exists.
const CHAIN: ChainId = ChainId::new(Network::Testnet, [7; 32]);
/// What a founder in its genesis file signs for.
const FOUNDING: ChainId = ChainId::founding(Network::Testnet);

/// A test account: an identity key plus a counter for announcement numbers.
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

    /// An announcement on the running chain.
    fn announce(&mut self, seq: u32, activation: u64, key: &PublicKey) -> Vec<u8> {
        self.announce_for(CHAIN, seq, activation, key)
    }

    fn announce_for(
        &mut self,
        chain: ChainId,
        seq: u32,
        activation: u64,
        key: &PublicKey,
    ) -> Vec<u8> {
        build_announcement(
            chain,
            DEFAULT_BACKEND,
            &mut *self.identity,
            seq,
            activation,
            key,
        )
        .unwrap()
    }
}

fn vote_key() -> (VoteKey<MemoryStore>, PublicKey) {
    VoteKey::generate(HEIGHT, MemoryStore::default()).unwrap()
}

/// A vote for chain `slot` from a key whose slot 0 is chain slot `first_slot`.
fn vote(key: &mut VoteKey<MemoryStore>, first_slot: u64, slot: u64) -> Vec<u8> {
    let leaf = (slot - first_slot) as u32;
    key.sign(leaf, MESSAGE).unwrap().to_bytes()
}

/// A registry with `account` as a genesis validator, and their key.
fn with_validator(account: &mut Account) -> (VoteKeys, VoteKey<MemoryStore>) {
    let (key, public) = vote_key();
    let mut registry = VoteKeys::default();
    let bytes = account.announce_for(FOUNDING, 1, 0, &public);
    let accepted = registry.announce_genesis(Network::Testnet, &bytes).unwrap();
    assert!(accepted.joined);
    assert_eq!(accepted.account, account.address);
    (registry, key)
}

#[test]
fn a_genesis_key_makes_a_validator_who_can_vote_for_its_whole_span() {
    let mut alice = Account::new(1);
    let (registry, mut key) = with_validator(&mut alice);

    assert_eq!(registry.validators_at(0), vec![alice.address]);
    for slot in 0..SLOTS {
        let signature = vote(&mut key, 0, slot);
        registry
            .verify_vote(alice.address, slot, MESSAGE, &signature)
            .unwrap_or_else(|e| panic!("slot {slot}: {e}"));
    }
}

#[test]
fn a_used_up_key_is_no_longer_a_validator() {
    let mut alice = Account::new(1);
    let (registry, _) = with_validator(&mut alice);
    assert_eq!(registry.validators_at(SLOTS - 1).len(), 1);
    assert!(registry.validators_at(SLOTS).is_empty());
    assert!(matches!(
        registry.verify_vote(alice.address, SLOTS, MESSAGE, &[0; 8]),
        Err(Error::NoKeyForSlot { .. })
    ));
}

#[test]
fn a_vote_for_the_wrong_slot_is_refused() {
    let mut alice = Account::new(1);
    let (registry, mut key) = with_validator(&mut alice);
    // Signed with leaf 3, presented as slot 4.
    let signature = vote(&mut key, 0, 3);
    assert!(matches!(
        registry.verify_vote(alice.address, 4, MESSAGE, &signature),
        Err(Error::BadVote(_))
    ));
}

#[test]
fn a_vote_for_a_different_message_is_refused() {
    let mut alice = Account::new(1);
    let (registry, mut key) = with_validator(&mut alice);
    let signature = vote(&mut key, 0, 0);
    assert!(registry
        .verify_vote(alice.address, 0, b"something else", &signature)
        .is_err());
}

#[test]
fn a_stranger_cannot_vote() {
    let mut alice = Account::new(1);
    let bob = Account::new(2);
    let (registry, mut key) = with_validator(&mut alice);
    let signature = vote(&mut key, 0, 0);
    assert!(matches!(
        registry.verify_vote(bob.address, 0, MESSAGE, &signature),
        Err(Error::NoKeyForSlot { .. })
    ));
}

#[test]
fn a_new_key_takes_over_exactly_at_its_activation_slot() {
    let mut alice = Account::new(1);
    let (mut registry, mut old) = with_validator(&mut alice);
    let (mut new, public) = vote_key();

    // Announced during slot 2, live at the earliest allowed slot.
    let now = 2;
    let activation = now + MIN_ACTIVATION_DELAY;
    let bytes = alice.announce(2, activation, &public);
    let accepted = registry.announce(CHAIN, now, &bytes).unwrap();
    assert!(!accepted.joined);
    assert_eq!(accepted.first_slot, activation);
    assert_eq!(registry.pending(now), vec![(alice.address, activation)]);

    // Before activation: the old key still votes.
    let before = activation - 1;
    let signature = vote(&mut old, 0, before);
    registry
        .verify_vote(alice.address, before, MESSAGE, &signature)
        .unwrap();

    // At activation: the new key votes, and the old key no longer counts.
    let signature = vote(&mut new, activation, activation);
    registry
        .verify_vote(alice.address, activation, MESSAGE, &signature)
        .unwrap();
    // The old key still has leaves left (activation < SLOTS), but it was cut off.
    assert!(activation < SLOTS);
    let signature = vote(&mut old, 0, activation);
    assert!(registry
        .verify_vote(alice.address, activation, MESSAGE, &signature)
        .is_err());
    assert_eq!(registry.activating_at(activation), vec![alice.address]);
    assert!(registry.pending(activation).is_empty());
}

#[test]
fn an_announcement_that_is_too_soon_is_refused() {
    let mut alice = Account::new(1);
    let (mut registry, _) = with_validator(&mut alice);
    let (_, public) = vote_key();
    let now = 2;
    let too_early = now + MIN_ACTIVATION_DELAY - 1;
    let bytes = alice.announce(2, too_early, &public);
    assert_eq!(
        registry.announce(CHAIN, now, &bytes),
        Err(Error::TooSoon {
            earliest: now + MIN_ACTIVATION_DELAY,
            got: too_early
        })
    );
}

#[test]
fn announcement_numbers_must_count_up_by_one() {
    let mut alice = Account::new(1);
    let (mut registry, _) = with_validator(&mut alice);
    let (_, public) = vote_key();
    let activation = 2 + MIN_ACTIVATION_DELAY;

    for wrong in [1, 3] {
        let bytes = alice.announce(wrong, activation, &public);
        assert_eq!(
            registry.announce(CHAIN, 2, &bytes),
            Err(Error::BadSequence {
                expected: 2,
                got: wrong
            })
        );
    }
    let bytes = alice.announce(2, activation, &public);
    registry.announce(CHAIN, 2, &bytes).unwrap();
    // Sending the same one again is a replay.
    assert!(matches!(
        registry.announce(CHAIN, 3, &bytes),
        Err(Error::BadSequence { .. })
    ));
}

#[test]
fn a_pending_key_can_be_replaced_before_it_goes_live() {
    let mut alice = Account::new(1);
    let (mut registry, _) = with_validator(&mut alice);
    let (mut first, first_public) = vote_key();
    let (mut second, second_public) = vote_key();
    let activation = 2 + MIN_ACTIVATION_DELAY + 2;

    registry
        .announce(CHAIN, 2, &alice.announce(2, activation, &first_public))
        .unwrap();
    registry
        .announce(CHAIN, 3, &alice.announce(3, activation, &second_public))
        .unwrap();

    let signature = vote(&mut second, activation, activation);
    registry
        .verify_vote(alice.address, activation, MESSAGE, &signature)
        .unwrap();
    let signature = vote(&mut first, activation, activation);
    assert!(registry
        .verify_vote(alice.address, activation, MESSAGE, &signature)
        .is_err());
}

#[test]
fn only_the_identity_owner_can_announce_for_an_account() {
    let mut alice = Account::new(1);
    let mut mallory = Account::new(9);
    let (mut registry, _) = with_validator(&mut alice);
    let (_, public) = vote_key();

    // Mallory signs an announcement: it creates HER validator, not alice's.
    let bytes = mallory.announce(1, 20, &public);
    let accepted = registry.announce(CHAIN, 2, &bytes).unwrap();
    assert_eq!(accepted.account, mallory.address);
    assert_ne!(accepted.account, alice.address);
    assert_eq!(registry.seq(alice.address), 1);
}

#[test]
fn a_tampered_announcement_is_refused() {
    let mut alice = Account::new(1);
    let (mut registry, _) = with_validator(&mut alice);
    let (_, public) = vote_key();
    let mut bytes = alice.announce(2, 2 + MIN_ACTIVATION_DELAY, &public);
    bytes[20] ^= 1; // inside the vote key
    assert!(registry.announce(CHAIN, 2, &bytes).is_err());
    bytes.truncate(10);
    assert_eq!(
        registry.announce(CHAIN, 2, &bytes),
        Err(Error::Malformed("announcement"))
    );
}

#[test]
fn accounts_with_a_quantum_vulnerable_scheme_are_refused() {
    let ed25519 = scheme_by_id(0).unwrap();
    assert!(!ed25519.quantum_safe());
    let mut identity = ed25519.generate().unwrap();
    let (_, public) = vote_key();
    let bytes = build_announcement(FOUNDING, ed25519, &mut *identity, 1, 0, &public).unwrap();
    assert!(matches!(
        VoteKeys::default().announce_genesis(Network::Testnet, &bytes),
        Err(Error::WeakScheme(_))
    ));
}

#[test]
fn genesis_keys_must_start_at_slot_zero() {
    let mut alice = Account::new(1);
    let (_, public) = vote_key();
    let bytes = alice.announce_for(FOUNDING, 1, 5, &public);
    assert!(matches!(
        VoteKeys::default().announce_genesis(Network::Testnet, &bytes),
        Err(Error::TooSoon { .. })
    ));
}

#[test]
fn only_the_newest_few_keys_are_kept() {
    let mut alice = Account::new(1);
    let (mut registry, _) = with_validator(&mut alice);

    // Chain keys back to back: key n covers slots [n*SLOTS, (n+1)*SLOTS).
    let rotations = MAX_KEYS_KEPT as u64 + 2;
    for n in 1..=rotations {
        let (_, public) = vote_key();
        let now = n * SLOTS - SLOTS / 2;
        let bytes = alice.announce(n as u32 + 1, n * SLOTS, &public);
        registry.announce(CHAIN, now, &bytes).unwrap();
    }
    // The newest key is findable; the very first has been forgotten.
    assert!(registry.key_at(alice.address, rotations * SLOTS).is_some());
    assert!(registry.key_at(alice.address, 0).is_none());
}
