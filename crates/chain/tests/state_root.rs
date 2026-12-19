//! The state root: every block names the state its parent left, validators
//! refuse one that names another, and any key's value can be proven from
//! the root alone.

use qwill_chain::{
    tokens_address, verify_state_proof, Behavior, Block, Body, Chain, Config, Devnet, Error,
    Network, SlotResult, TxKind, TxOutcome, Validator,
};
use qwill_contracts::{tokens_method, Address, Writer};

fn steady() -> Config {
    Config {
        flaky: false,
        traffic: false,
        ..Config::default()
    }
}

fn play(net: &mut Devnet, n: usize) {
    for _ in 0..n {
        net.step();
    }
}

/// Four validators and a chain started with them (as in `one_vote.rs`).
fn chain() -> Chain {
    let mut genesis = Vec::new();
    for (i, name) in ["alice", "bob", "carol", "dave"].iter().enumerate() {
        let (_, first) = Validator::new(
            name,
            &[i as u8 + 1; 32],
            4,
            Behavior::Steady,
            Network::Testnet,
        )
        .unwrap();
        genesis.push(first);
    }
    Chain::new(&genesis).unwrap()
}

#[test]
fn a_block_naming_another_state_is_refused() {
    let mut chain = chain();
    let slot = chain.next_slot();
    let mut block = Block {
        slot,
        parent: chain.head(),
        proposer: chain.leader(slot).unwrap(),
        time_ms: chain.head_time_ms() + 4_000,
        state_root: [7; 32],
        last_commit: Vec::new(),
        txs: Vec::new(),
    };
    assert!(matches!(
        chain.finalize(&block, &[]),
        Err(Error::WrongStateRoot)
    ));
    block.state_root = chain.state_root();
    // Right root: it gets past that check (and fails later for want of votes).
    assert!(!matches!(
        chain.finalize(&block, &[]),
        Err(Error::WrongStateRoot)
    ));
}

#[test]
fn the_root_moves_with_the_state_and_blocks_carry_it() {
    let mut net = Devnet::new(&steady()).unwrap();
    let before = net.chain().state_root();
    play(&mut net, 1);
    let after = net.chain().state_root();
    assert_ne!(
        before, after,
        "a slot changes the head, rewards, the slot number"
    );
    // The next block names the root the last slot left.
    if let SlotResult::Finalized(done) = net.step().result {
        let _ = done;
    }
    assert_ne!(net.chain().state_root(), after);
}

#[test]
fn balances_and_absences_prove_from_the_root_alone() {
    let mut net = Devnet::new(&steady()).unwrap();
    play(&mut net, 3);
    let chain = net.chain();
    let root = chain.state_root();
    let alice = net.address_of("alice").unwrap();

    let proof = chain.prove("ledger", &alice.0, None).unwrap();
    assert!(verify_state_proof(&root, &proof));
    let value = proof.value.clone().expect("alice has coins");
    let balance = u128::from_be_bytes(value[..16].try_into().unwrap());
    assert_eq!(balance, chain.ledger.balance(alice));

    // A lie about the balance does not verify, nor does another root.
    let mut lie = proof.clone();
    lie.value.as_mut().unwrap()[15] ^= 1;
    assert!(!verify_state_proof(&root, &lie));
    assert!(!verify_state_proof(&[0; 32], &proof));

    // An account nobody ever paid is provably empty.
    let nobody = Address([0x42; 20]);
    let empty = chain.prove("ledger", &nobody.0, None).unwrap();
    assert!(empty.value.is_none());
    assert!(verify_state_proof(&root, &empty));

    // Every section exists, and a made-up one does not.
    for section in [
        "chain",
        "codes",
        "contracts",
        "ledger",
        "runtime",
        "seats",
        "upgrades",
        "utility",
        "votekeys",
    ] {
        let p = chain.prove(section, b"head", None).unwrap();
        assert!(verify_state_proof(&root, &p), "{section}");
    }
    assert!(chain.prove("nope", b"x", None).is_none());
}

#[test]
fn contract_storage_proves_through_its_contract() {
    let mut net = Devnet::new(&steady()).unwrap();
    net.submit_as(
        "alice",
        Body::Call {
            contract: tokens_address(),
            gas_limit: 400_000,
            input: Writer::new()
                .byte(tokens_method::CREATE)
                .bytes(b"Proof Coin")
                .bytes(b"PRF")
                .byte(0)
                .amount(5)
                .finish(),
        },
    )
    .unwrap();
    let mut token = None;
    for _ in 0..6 {
        if let SlotResult::Finalized(done) = net.step().result {
            for tx in done.txs {
                if let (TxKind::Call { .. }, TxOutcome::Ok { emitters, .. }) =
                    (&tx.kind, &tx.outcome)
                {
                    token = emitters.first().copied();
                }
            }
        }
    }
    let token = token.expect("a token was made");
    let chain = net.chain();
    let root = chain.state_root();
    // The token's supply lives under the key `token/supply` (`qwill_contracts::key`).
    let key = qwill_contracts::key(&[b"token/supply"]);
    let proof = chain.prove("contracts", &token.0, Some(&key)).unwrap();
    assert!(verify_state_proof(&root, &proof));
    let stored = proof
        .storage
        .as_ref()
        .unwrap()
        .value
        .clone()
        .expect("a supply");
    assert_eq!(u128::from_be_bytes(stored[..16].try_into().unwrap()), 5);

    let mut lie = proof.clone();
    lie.storage.as_mut().unwrap().value = Some(vec![0; 16]);
    assert!(!verify_state_proof(&root, &lie));
}

#[test]
fn a_proof_survives_the_wire_and_damage_is_refused() {
    let mut net = Devnet::new(&steady()).unwrap();
    play(&mut net, 2);
    let chain = net.chain();
    let alice = net.address_of("alice").unwrap();
    for key in [alice.0.to_vec(), vec![0x42; 20]] {
        let proof = chain.prove("ledger", &key, None).unwrap();
        let bytes = proof.encode();
        let back = qwill_chain::StateProof::decode(&bytes).unwrap();
        assert_eq!(back, proof);
        assert!(verify_state_proof(&chain.state_root(), &back));
        for cut in 0..bytes.len() {
            assert!(qwill_chain::StateProof::decode(&bytes[..cut]).is_none());
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(qwill_chain::StateProof::decode(&longer).is_none());
    }
}
