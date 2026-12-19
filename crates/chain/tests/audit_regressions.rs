//! Regression tests for the December 2026 security review (QW-01, QW-03).
//! Each test is the review's proof of concept, turned around to show the
//! attack no longer works. QW-07's test lives in `fees.rs`.

use qwill_chain::{
    runtime_hash, Allocation, Behavior, Block, Body, Chain, Coin, Error, Genesis, Network, Tx,
    TxOutcome, Validator, Vote, SLOTS_PER_EPOCH,
};

const V2: &[u8] = include_bytes!("fixtures/runtime-v2.elf");
const BROKEN: &[u8] = include_bytes!("fixtures/runtime-broken.elf");
const HOG: &[u8] = include_bytes!("fixtures/runtime-hog.elf");
const V3: &[u8] = include_bytes!("fixtures/runtime-v3.elf");

const NAMES: [&str; 4] = ["alice", "bob", "carol", "dave"];

/// A testnet of `n` founders with keys covering `2^height` slots; each
/// founder holds 1,000 QWL spare.
fn testnet(n: usize, height: u8) -> (Chain, Vec<Validator>) {
    let mut start = Genesis::new(Network::Testnet);
    let mut validators = Vec::new();
    for (i, name) in NAMES.iter().take(n).enumerate() {
        let (v, first) = Validator::new(
            name,
            &[i as u8 + 1; 32],
            height,
            Behavior::Steady,
            Network::Testnet,
        )
        .unwrap();
        start.founders.push(first);
        start.allocations.push(Allocation {
            label: "spare".into(),
            coin: Coin::Native,
            who: v.address,
            amount: 1_000_000_000_000,
        });
        validators.push(v);
    }
    (Chain::from_genesis(&start).unwrap(), validators)
}

fn run_block(chain: &mut Chain, vs: &mut [Validator], txs: Vec<Tx>) -> qwill_chain::Finalized {
    let slot = chain.next_slot();
    let block = Block {
        slot,
        parent: chain.head(),
        proposer: chain.leader(slot).unwrap(),
        time_ms: chain.head_time_ms() + 4_000,
        state_root: chain.state_root(),
        last_commit: chain.head_votes().to_vec(),
        txs,
    };
    let id = block.hash();
    let votes: Vec<Vote> = vs.iter_mut().filter_map(|v| v.vote(slot, &id)).collect();
    chain.finalize(&block, &votes).unwrap()
}

fn signed(v: &mut Validator, chain: &Chain, body: Body) -> Tx {
    let nonce = chain.ledger.nonce(v.address);
    Tx::Signed(v.sign_tx(chain.chain_id(), nonce, body).unwrap())
}

fn fund(chain: &mut Chain, vs: &mut [Validator], to: qwill_contracts::Address, amount: u128) {
    let tx = signed(
        &mut vs[0],
        chain,
        Body::Transfer {
            coin: Coin::Native,
            to,
            amount,
        },
    );
    run_block(chain, vs, vec![tx]);
}

#[test]
fn qw01_a_seat_cannot_wait_far_ahead_without_voting() {
    // The attack: bonded seats whose first key goes live epochs away. They
    // never vote on blocks but used to count in the upgrade vote and toward
    // MAX_SEATS. Now an application must go live within about one epoch.
    let (mut chain, mut vs) = testnet(4, 4);
    let far = 40 * SLOTS_PER_EPOCH;
    let (phantom, announcement) =
        Validator::new_joining("phantom", &[200; 32], 4, far, chain.chain_id()).unwrap();
    fund(&mut chain, &mut vs, phantom.address, 1_000_000_000);
    let err = chain
        .admit(
            chain.next_slot(),
            &Tx::Announce(announcement.clone()),
            &mut Default::default(),
        )
        .unwrap_err();
    assert!(matches!(err, Error::JoinTooLate { .. }), "{err}");
    // Included by a proposer anyway, it opens no seat.
    let done = run_block(&mut chain, &mut vs, vec![Tx::Announce(announcement)]);
    assert!(!chain.seats.holds(phantom.address), "{:?}", done.txs);
    // The next epoch start is still fine.
    let (joiner, next) =
        Validator::new_joining("joiner", &[201; 32], 4, SLOTS_PER_EPOCH, chain.chain_id()).unwrap();
    fund(&mut chain, &mut vs, joiner.address, 1_000_000_000);
    chain
        .admit(
            chain.next_slot(),
            &Tx::Announce(next.clone()),
            &mut Default::default(),
        )
        .expect("a seat starting at the next epoch is fine");
}

#[test]
fn qw01_only_live_validators_vote_on_upgrades() {
    // A seat that has applied but whose key is not live yet takes no part.
    let (mut chain, mut vs) = testnet(4, 4);
    let (mut waiting, announcement) =
        Validator::new_joining("waiting", &[202; 32], 4, SLOTS_PER_EPOCH, chain.chain_id())
            .unwrap();
    fund(&mut chain, &mut vs, waiting.address, 1_000_000_000);
    run_block(&mut chain, &mut vs, vec![Tx::Announce(announcement)]);
    assert!(chain.seats.holds(waiting.address));
    assert!(!chain
        .validators(chain.next_slot())
        .contains(&waiting.address));

    let propose = signed(
        &mut waiting,
        &chain,
        Body::ProposeRuntime { code: V2.to_vec() },
    );
    assert!(matches!(
        chain.admit(chain.next_slot(), &propose, &mut Default::default()),
        Err(Error::UpgradeRefused(_))
    ));
    let done = run_block(&mut chain, &mut vs, vec![propose]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Rejected { .. }));
    assert_eq!(done.txs[0].fee, 0);

    // The needed count is over the 4 live validators, not the 5 seats.
    let tx = signed(
        &mut vs[0],
        &chain,
        Body::ProposeRuntime { code: V2.to_vec() },
    );
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(
        matches!(
            done.txs[0].outcome,
            TxOutcome::Proposed {
                approvals: 1,
                needed: 3,
                ..
            }
        ),
        "{:?}",
        done.txs[0].outcome
    );
}

#[test]
fn qw03_a_runtime_that_fails_its_smoke_test_is_refused() {
    // A runtime that only answers VERSION used to be accepted and then
    // could never be replaced. Now it is refused at proposal time.
    let (mut chain, mut vs) = testnet(1, 4);
    let mut broken_now = V2.to_vec();
    // Corrupt the code past the headers: still an ELF, no longer a runtime.
    let n = broken_now.len();
    for b in &mut broken_now[n / 2..n / 2 + 64] {
        *b = 0;
    }
    let tx = signed(
        &mut vs[0],
        &chain,
        Body::ProposeRuntime { code: broken_now },
    );
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    match &done.txs[0].outcome {
        TxOutcome::Failed { reason, .. } => assert!(reason.contains("runtime"), "{reason}"),
        other => panic!("{other:?}"),
    }
    assert!(chain.upgrades().open().is_none());
}

#[test]
fn qw03_a_broken_runtime_can_still_be_replaced() {
    // The attack: a runtime that works when proposed, then fails every call
    // once live. Governance used to pass through the runtime, so it could
    // never be replaced. Now the node handles it alone.
    let (mut chain, mut vs) = testnet(1, 14);
    let tx = signed(
        &mut vs[0],
        &chain,
        Body::ProposeRuntime {
            code: BROKEN.to_vec(),
        },
    );
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    let at = match done.txs[0].outcome {
        TxOutcome::Proposed {
            activates_at: Some(at),
            ..
        } => at,
        ref other => panic!("{other:?}"),
    };
    while chain.next_slot() < at {
        chain.skip_slot();
    }
    run_block(&mut chain, &mut vs, Vec::new());
    assert_eq!(chain.runtime().version(), 2, "the broken runtime is live");
    // The block it took over in was paid by the old runtime before the
    // switch; the next one is paid by the broken one, which pays nothing.
    let done = run_block(&mut chain, &mut vs, Vec::new());
    assert!(done.rewards.is_empty(), "it pays nothing: it is broken");
    let transfer = signed(
        &mut vs[0],
        &chain,
        Body::Transfer {
            coin: Coin::Native,
            to: qwill_contracts::Address([9; 20]),
            amount: 1,
        },
    );
    let done = run_block(&mut chain, &mut vs, vec![transfer]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Rejected { .. }));

    // Still, the sole validator replaces it.
    let tx = signed(
        &mut vs[0],
        &chain,
        Body::ProposeRuntime { code: V3.to_vec() },
    );
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    let at = match done.txs[0].outcome {
        TxOutcome::Proposed {
            activates_at: Some(at),
            version: 3,
            ..
        } => at,
        ref other => panic!("{other:?}"),
    };
    while chain.next_slot() < at {
        chain.skip_slot();
    }
    let done = run_block(&mut chain, &mut vs, Vec::new());
    let upgraded = done.upgraded.expect("version 3 took over");
    assert_eq!(upgraded.hash, runtime_hash(V3));
    assert_eq!(chain.runtime().version(), 3);
    let done = run_block(&mut chain, &mut vs, Vec::new());
    assert!(!done.rewards.is_empty(), "rewards are paid again");
}

#[test]
fn qw02_a_gas_flood_during_rotation_no_longer_halts_the_chain() {
    // The attack: fill blocks with calls asking for 5M gas each just as
    // every validator rotates its vote key. Announcements used to wait
    // behind them, miss their window, get dropped, and leave every
    // validator holding a key the chain never registered: a permanent halt.
    use qwill_chain::{Config, Devnet, SlotResult};
    let config = Config {
        validators: 4,
        key_height: 5,
        flaky: false,
        traffic: false,
        ..Config::default()
    };
    let mut net = Devnet::new(&config).unwrap();
    let spam = net.create_wallet("spam").unwrap();
    net.faucet(spam).unwrap();
    // Rotations start around slot 20 (32-slot keys).
    while net.chain().next_slot() < 19 {
        net.step();
    }
    for _ in 0..24 {
        net.submit_as(
            "spam",
            Body::Call {
                contract: qwill_contracts::Address([0x55; 20]),
                gas_limit: 5_000_000,
                input: Vec::new(),
            },
        )
        .unwrap();
    }
    // Run well past several rotations (keys last 32 slots).
    let mut finalized = 0;
    for _ in 0..100 {
        if let SlotResult::Finalized(_) = net.step().result {
            finalized += 1;
        }
    }
    assert!(finalized >= 95, "only {finalized} of 100 slots were final");
    let next = net.chain().next_slot();
    assert_eq!(
        net.chain().validators(next).len(),
        4,
        "every validator still has a live key"
    );
}

#[test]
fn qw15_a_runtime_that_floods_the_ledger_is_refused() {
    // A runtime that creates 100,000 accounts per APPLY: the node stops it
    // at its write limit, so it fails the smoke test and is never voted on.
    let (mut chain, mut vs) = testnet(1, 4);
    let accounts_before = chain.ledger.len();
    let tx = signed(
        &mut vs[0],
        &chain,
        Body::ProposeRuntime { code: HOG.to_vec() },
    );
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    match &done.txs[0].outcome {
        TxOutcome::Failed { reason, .. } => assert!(reason.contains("ledger writes"), "{reason}"),
        other => panic!("{other:?}"),
    }
    assert!(chain.upgrades().open().is_none());
    // The smoke test ran on throwaway state: nothing leaked into the chain.
    assert!(chain.ledger.len() < accounts_before + 10);
}

#[test]
fn qw11_an_announcement_for_one_chain_is_refused_by_another() {
    // Two testnets with the same founders but different genesis files (a
    // reset, say): same network, same accounts, different chains.
    let (mut a, mut va) = testnet(4, 4);
    let mut other = Genesis::new(Network::Testnet);
    for (i, name) in NAMES.iter().enumerate() {
        let (_, first) = Validator::new(
            name,
            &[i as u8 + 1; 32],
            4,
            Behavior::Steady,
            Network::Testnet,
        )
        .unwrap();
        other.founders.push(first);
    }
    let b = Chain::from_genesis(&other).unwrap();
    assert_ne!(a.chain_id(), b.chain_id());

    // A seat application signed for chain A...
    let (joiner, bytes) =
        Validator::new_joining("joiner", &[201; 32], 4, SLOTS_PER_EPOCH, a.chain_id()).unwrap();
    fund(&mut a, &mut va, joiner.address, 1_000_000_000);
    let slot = a.next_slot();
    assert!(a
        .admit(slot, &Tx::Announce(bytes.clone()), &mut Default::default())
        .is_ok());
    // ...is not valid on chain B, where it would lock the bond.
    assert!(b
        .admit(slot, &Tx::Announce(bytes), &mut Default::default())
        .is_err());

    // A founder's genesis announcement cannot be replayed into a running chain.
    let (_, founding) =
        Validator::new("late", &[202; 32], 4, Behavior::Steady, Network::Testnet).unwrap();
    assert!(a
        .admit(
            a.next_slot(),
            &Tx::Announce(founding),
            &mut Default::default()
        )
        .is_err());
}

#[test]
fn qw11_a_transaction_for_one_chain_is_refused_by_another() {
    let (a, mut va) = testnet(4, 4);
    let mut other = Genesis::new(Network::Testnet);
    for (i, name) in NAMES.iter().enumerate() {
        let (_, first) = Validator::new(
            name,
            &[i as u8 + 1; 32],
            4,
            Behavior::Steady,
            Network::Testnet,
        )
        .unwrap();
        other.founders.push(first);
        other.allocations.push(Allocation {
            label: "spare".into(),
            coin: Coin::Native,
            who: va[i].address,
            amount: 7,
        });
    }
    let b = Chain::from_genesis(&other).unwrap();
    let to = va[1].address;
    let tx = signed(
        &mut va[0],
        &a,
        Body::Transfer {
            coin: Coin::Native,
            to,
            amount: 1,
        },
    );
    assert!(a.admit(0, &tx, &mut Default::default()).is_ok());
    assert!(matches!(
        b.admit(0, &tx, &mut Default::default()),
        Err(qwill_chain::Error::Crypto(_))
    ));
}

#[test]
fn qw10_a_replayed_journal_reaches_the_same_balances() {
    // The consensus review's scenario: a gas flood across key rotations,
    // journaled, then replayed on a fresh devnet. The journal now keeps only
    // the votes the chain counted, so the replay pays exactly the same.
    use qwill_chain::{Config, Devnet, SlotResult};
    let config = Config {
        validators: 4,
        key_height: 5,
        flaky: false,
        traffic: false,
        ..Config::default()
    };
    let mut net = Devnet::new(&config).unwrap();
    let spam = net.create_wallet("spam").unwrap();
    net.faucet(spam).unwrap();
    let mut inputs = net.take_inputs();
    let mut live = Vec::new();
    while net.chain().next_slot() < 19 {
        live.push(net.step());
        inputs.extend(net.take_inputs());
    }
    for _ in 0..24 {
        net.submit_as(
            "spam",
            Body::Call {
                contract: qwill_contracts::Address([0x55; 20]),
                gas_limit: 5_000_000,
                input: Vec::new(),
            },
        )
        .unwrap();
    }
    inputs.extend(net.take_inputs());
    for _ in 0..80 {
        live.push(net.step());
        inputs.extend(net.take_inputs());
    }

    let mut again = Devnet::new(&config).unwrap();
    let mut replayed = Vec::new();
    for input in &inputs {
        if let Some(report) = again.replay(input).unwrap() {
            replayed.push(report);
        }
    }
    let finals = |reports: &[qwill_chain::SlotReport]| -> Vec<u64> {
        reports
            .iter()
            .filter(|r| matches!(r.result, SlotResult::Finalized(_)))
            .map(|r| r.slot)
            .collect()
    };
    assert_eq!(finals(&live), finals(&replayed), "the same slots are final");
    assert_eq!(net.chain().ledger.issued(), again.chain().ledger.issued());
    for (name, address) in net.accounts() {
        assert_eq!(
            net.chain().ledger.balance(address),
            again.chain().ledger.balance(address),
            "{name}"
        );
    }
}

#[test]
fn qw12_padding_a_block_does_not_take_the_others_reward() {
    // The consensus review's proof: the proposer fills its block with 64
    // transfers to itself. Its own transactions no longer earn points, so
    // the other validators' share stays what it is in an empty block.
    let (mut chain, mut vs) = testnet(4, 4);
    let others = |chain: &Chain, vs: &[Validator], leader| -> u128 {
        vs.iter()
            .filter(|v| v.address != leader)
            .map(|v| chain.ledger.balance(v.address))
            .sum()
    };
    let leader = chain.leader(chain.next_slot()).unwrap();
    let li = vs.iter().position(|v| v.address == leader).unwrap();
    let before = others(&chain, &vs, leader);
    run_block(&mut chain, &mut vs, vec![]);
    let empty_share = others(&chain, &vs, leader) - before;

    for _ in 0..3 {
        run_block(&mut chain, &mut vs, vec![]);
    }
    assert_eq!(chain.leader(chain.next_slot()).unwrap(), leader);
    let n0 = chain.ledger.nonce(leader);
    let chain_id = chain.chain_id();
    let txs: Vec<Tx> = (0..64)
        .map(|i| {
            Tx::Signed(
                vs[li]
                    .sign_tx(
                        chain_id,
                        n0 + i,
                        Body::Transfer {
                            coin: Coin::Native,
                            to: leader,
                            amount: 1,
                        },
                    )
                    .unwrap(),
            )
        })
        .collect();
    let before = others(&chain, &vs, leader);
    let done = run_block(&mut chain, &mut vs, txs);
    assert_eq!(done.txs.len(), 64);
    let padded_share = others(&chain, &vs, leader) - before;
    // They split the padding's fees too, so they get at least as much.
    assert!(
        padded_share >= empty_share,
        "others got {padded_share}, {empty_share} in an empty block"
    );
}

#[test]
fn qw18_a_seat_cannot_rotate_its_way_in_mid_epoch() {
    let (mut chain, mut vs) = testnet(4, 6);
    let (mut joiner, bytes) =
        Validator::new_joining("joiner", &[42; 32], 6, SLOTS_PER_EPOCH, chain.chain_id()).unwrap();
    fund(&mut chain, &mut vs, joiner.address, 1_000_000_000);
    run_block(&mut chain, &mut vs, vec![Tx::Announce(bytes)]);
    assert!(chain.seats.holds(joiner.address));
    // The trick: "rotate" the pending first key to one live in a few slots.
    let now = chain.next_slot();
    let Some(qwill_chain::Action::Announce(rotation)) =
        joiner.rotate_now(now - 2, chain.chain_id()).unwrap()
    else {
        panic!("a rotation")
    };
    let done = run_block(&mut chain, &mut vs, vec![Tx::Announce(rotation)]);
    assert!(
        matches!(&done.txs[0].outcome, TxOutcome::Rejected { reason } if reason.contains("starts voting")),
        "{:?}",
        done.txs[0].outcome
    );
    assert_eq!(
        chain.validators(now + 10).len(),
        4,
        "no one joined mid-epoch"
    );
}

#[test]
fn qw20_a_founder_named_twice_is_refused() {
    let mut start = Genesis::new(Network::Testnet);
    let (_, first) =
        Validator::new("alice", &[1; 32], 4, Behavior::Steady, Network::Testnet).unwrap();
    // The same account again, with its next announcement number.
    let scheme = qwill_crypto::schemes::ml_dsa::DEFAULT_BACKEND;
    let mut identity = scheme.generate_from_seed(&[1; 32]).unwrap();
    let (_, key) = qwill_votes::VoteKey::generate(4, qwill_votes::MemoryStore::default()).unwrap();
    let again = qwill_chain::build_announcement(
        qwill_chain::ChainId::founding(Network::Testnet),
        scheme,
        &mut *identity,
        2,
        0,
        &key,
    )
    .unwrap();
    start.founders = vec![first, again];
    let refused = Chain::from_genesis(&start);
    assert!(
        matches!(&refused, Err(qwill_chain::Error::BadGenesis(why)) if why.contains("twice")),
        "{:?}",
        refused.err()
    );
}

#[test]
fn qw19_a_lapsed_proposer_waits_before_proposing_again() {
    let (mut chain, mut vs) = testnet(4, 14);
    let propose = |chain: &mut Chain, vs: &mut Vec<Validator>| {
        let tx = signed(
            &mut vs[0],
            chain,
            Body::ProposeRuntime { code: V2.to_vec() },
        );
        run_block(chain, vs, vec![tx]).txs[0].outcome.clone()
    };
    assert!(matches!(
        propose(&mut chain, &mut vs),
        TxOutcome::Proposed { .. }
    ));
    // Nobody approves; it lapses after two epochs.
    let lapse = chain.next_slot() + 2 * SLOTS_PER_EPOCH;
    while chain.next_slot() < lapse {
        chain.skip_slot();
    }
    match propose(&mut chain, &mut vs) {
        TxOutcome::Failed { reason, .. } => assert!(reason.contains("lapsed"), "{reason}"),
        other => panic!("{other:?}"),
    }
    // Others are not held up.
    let tx = signed(
        &mut vs[1],
        &chain,
        Body::ProposeRuntime { code: V2.to_vec() },
    );
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(
        matches!(done.txs[0].outcome, TxOutcome::Proposed { .. }),
        "{:?}",
        done.txs[0].outcome
    );
}

#[test]
fn qw25_slh_dsa_signature_checks_pay_their_real_cost() {
    use qwill_contracts::Backend;
    let registry = qwill_chain::Registry::default();
    let world = registry.world(None);
    let slh = [qwill_crypto::schemes::ids::SLH_DSA, 0, 0];
    let ml = [qwill_crypto::schemes::ml_dsa::DEFAULT_BACKEND.id(), 0, 0];
    assert_eq!(world.verify_gas(&slh), qwill_contracts::gas::VERIFY_SLOW);
    assert_eq!(world.verify_gas(&ml), qwill_contracts::gas::VERIFY);
}
