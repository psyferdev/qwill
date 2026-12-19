//! The on-chain runtime and forkless upgrades.
//!
//! Dev notes:
//! - The genesis runtime must agree with the node's own price list and
//!   economics (`settings.rs`), which clients still use for quotes. The first
//!   group holds the two together.
//! - The upgrade tests propose `tests/fixtures/runtime-v2.elf`: the same
//!   program built with `--features upgrade-test`, spec version 2, and a
//!   doubled base fee so the swap is visible. Rebuild both with
//!   `runtime/build.sh`.
//! - Vote keys cover `2^height` slots counted from slot 0, and an upgrade
//!   lands at least one epoch (2,664 slots) out, so the activation test uses
//!   one founder with a height-13 key and skips the slots in between.

use qwill_chain::{
    fee_cap, runtime_hash, Allocation, Behavior, Block, Body, Chain, Coin, Error, Genesis, Network,
    Runtime, Tx, TxOutcome, Validator, Vote, Wallet, FEE_BASE, FEE_PER_DEPLOY_BYTE, FEE_PER_GAS,
    GENESIS_RUNTIME, SLOTS_PER_EPOCH,
};
use qwill_contracts::Address;

const V2: &[u8] = include_bytes!("fixtures/runtime-v2.elf");

// ── The genesis runtime ─────────────────────────────────────────────────

#[test]
fn the_genesis_runtime_is_version_one() {
    let runtime = Runtime::genesis();
    assert_eq!(runtime.version(), 1);
    assert_eq!(runtime.hash(), runtime_hash(GENESIS_RUNTIME));
    let v2 = Runtime::load(V2).unwrap();
    assert_eq!(v2.version(), 2);
    assert_ne!(v2.hash(), runtime.hash());
}

#[test]
fn its_price_list_matches_the_one_clients_use() {
    let (chain, _) = validator_set(4, 4);
    let bodies = [
        Body::Transfer {
            coin: Coin::Native,
            to: Address([9; 20]),
            amount: 5,
        },
        Body::Leave,
        Body::Call {
            contract: Address([9; 20]),
            gas_limit: 12_345,
            input: vec![1, 2, 3],
        },
        Body::Call {
            contract: Address([9; 20]),
            gas_limit: u64::MAX,
            input: Vec::new(),
        },
        Body::CallWith {
            contract: Address([9; 20]),
            gas_limit: 777,
            value: vec![(Coin::Native, 42)],
            input: Vec::new(),
        },
        Body::Deploy {
            salt: 3,
            gas_limit: 50_000,
            code: vec![0; 1000],
            init: vec![7],
        },
        Body::ProposeRuntime { code: vec![0; 300] },
        Body::ApproveRuntime { hash: [1; 32] },
    ];
    for body in &bodies {
        assert_eq!(chain.fee_cap(body).unwrap(), fee_cap(body), "{body:?}");
    }
}

#[test]
fn its_economics_match_the_network_settings() {
    for network in [Network::Testnet, Network::Mainnet] {
        let chain = match network {
            Network::Testnet => validator_set(4, 4).0,
            Network::Mainnet => mainnet(),
        };
        let rules = network.params();
        for slot in [0, 1, 5_000_000, 40_000_000, u64::MAX] {
            let params = chain.runtime_params(slot, 7).unwrap();
            assert_eq!(params.fee_base, FEE_BASE);
            assert_eq!(params.fee_per_gas, FEE_PER_GAS);
            assert_eq!(params.fee_per_deploy_byte, FEE_PER_DEPLOY_BYTE);
            assert_eq!(params.reward_per_seat, rules.reward_per_seat_at(slot));
            assert_eq!(params.reward_pool, rules.reward_pool(slot, 7));
            assert_eq!(params.halving_slots, rules.halving_slots);
        }
    }
}

#[test]
fn a_runtime_that_is_not_one_is_refused() {
    assert!(matches!(
        Runtime::load(b"not an elf"),
        Err(Error::UpgradeRefused(_))
    ));
    assert!(matches!(
        Runtime::load(&vec![0; 300 * 1024]),
        Err(Error::UpgradeRefused(_))
    ));
}

// ── Upgrades ────────────────────────────────────────────────────────────

const NAMES: [&str; 4] = ["alice", "bob", "carol", "dave"];

/// A testnet of `n` founders whose vote keys cover `2^height` slots. The
/// first founder also holds spare coins.
fn validator_set(n: usize, height: u8) -> (Chain, Vec<Validator>) {
    let mut validators = Vec::new();
    let mut start = Genesis::new(Network::Testnet);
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
            amount: 1_000_000_000,
        });
        validators.push(v);
    }
    (Chain::from_genesis(&start).unwrap(), validators)
}

fn mainnet() -> Chain {
    let mut start = Genesis::new(Network::Mainnet);
    let bond = Network::Mainnet.params().seat_bond;
    let mut rest = qwill_chain::MAINNET_SUPPLY;
    for i in 0..4u8 {
        let (v, first) = Validator::new(
            NAMES[i as usize],
            &[i + 1; 32],
            4,
            Behavior::Steady,
            Network::Mainnet,
        )
        .unwrap();
        start.founders.push(first);
        start.allocations.push(Allocation {
            label: "founder".into(),
            coin: Coin::Native,
            who: v.address,
            amount: bond,
        });
        rest -= bond;
    }
    start.allocations.push(Allocation {
        label: "rest".into(),
        coin: Coin::Native,
        who: Address([3; 20]),
        amount: rest,
    });
    Chain::from_genesis(&start).unwrap()
}

/// Finalizes one block with `txs`, everyone voting.
fn run_block(
    chain: &mut Chain,
    validators: &mut [Validator],
    txs: Vec<Tx>,
) -> qwill_chain::Finalized {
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
    let votes: Vec<Vote> = validators
        .iter_mut()
        .filter_map(|v| v.vote(slot, &id))
        .collect();
    chain.finalize(&block, &votes).unwrap()
}

fn signed(v: &mut Validator, chain: &Chain, body: Body) -> Tx {
    let nonce = chain.ledger.nonce(v.address);
    Tx::Signed(v.sign_tx(chain.chain_id(), nonce, body).unwrap())
}

fn propose(v: &mut Validator, chain: &Chain, code: &[u8]) -> Tx {
    signed(
        v,
        chain,
        Body::ProposeRuntime {
            code: code.to_vec(),
        },
    )
}

fn approve(v: &mut Validator, chain: &Chain, hash: [u8; 32]) -> Tx {
    signed(v, chain, Body::ApproveRuntime { hash })
}

fn reason(outcome: &TxOutcome) -> &str {
    match outcome {
        TxOutcome::Failed { reason, .. } | TxOutcome::Rejected { reason } => reason,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn more_than_two_thirds_of_the_seats_must_approve() {
    let (mut chain, mut vs) = validator_set(4, 4);
    let hash = runtime_hash(V2);

    let tx = propose(&mut vs[0], &chain, V2);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    match &done.txs[0].outcome {
        TxOutcome::Proposed {
            hash: got,
            version,
            approvals,
            needed,
            activates_at,
        } => {
            assert_eq!(*got, hash);
            assert_eq!((*version, *approvals, *needed), (2, 1, 3));
            assert_eq!(*activates_at, None);
        }
        other => panic!("{other:?}"),
    }
    // A proposal pays for its bytes.
    assert_eq!(
        done.txs[0].fee,
        FEE_BASE + V2.len() as u128 * FEE_PER_DEPLOY_BYTE
    );

    let tx = approve(&mut vs[1], &chain, hash);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(matches!(
        done.txs[0].outcome,
        TxOutcome::Approved {
            approvals: 2,
            needed: 3,
            activates_at: None,
            ..
        }
    ));

    let slot = chain.next_slot();
    let tx = approve(&mut vs[2], &chain, hash);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    let want = (slot / SLOTS_PER_EPOCH + 2) * SLOTS_PER_EPOCH;
    match done.txs[0].outcome {
        TxOutcome::Approved {
            approvals: 3,
            activates_at: Some(at),
            ..
        } => assert_eq!(at, want, "a full epoch of notice, then an epoch start"),
        ref other => panic!("{other:?}"),
    }
    assert_eq!(chain.upgrades().open().unwrap().activates_at, Some(want));

    // Approving twice, or once it is scheduled, does nothing new.
    let tx = approve(&mut vs[3], &chain, hash);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(reason(&done.txs[0].outcome).contains("already approved"));
    // Still version 1 until the epoch comes.
    assert_eq!(chain.runtime().version(), 1);
}

#[test]
fn only_voting_seats_take_part() {
    let (mut chain, mut vs) = validator_set(4, 4);
    let mut outsider = Wallet::new("outsider", &[50; 32]).unwrap();
    let tx = Tx::Signed(
        outsider
            .sign_tx(
                chain.chain_id(),
                0,
                Body::ProposeRuntime { code: V2.to_vec() },
            )
            .unwrap(),
    );
    // Can't pay the fee: refused before the runtime even gets to the vote.
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Rejected { .. }));

    // Funded, it is still refused before paying (QW-01, QW-03): only
    // validators with a live vote key take part in upgrades.
    let tx = signed(
        &mut vs[0],
        &chain,
        Body::Transfer {
            coin: Coin::Native,
            to: outsider.address,
            amount: 10_000_000,
        },
    );
    run_block(&mut chain, &mut vs, vec![tx]);
    let before = chain.ledger.balance(outsider.address);
    let tx = Tx::Signed(
        outsider
            .sign_tx(
                chain.chain_id(),
                0,
                Body::ProposeRuntime { code: V2.to_vec() },
            )
            .unwrap(),
    );
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(reason(&done.txs[0].outcome).contains("only a validator"));
    assert_eq!(done.txs[0].fee, 0);
    assert_eq!(chain.ledger.balance(outsider.address), before);
    assert!(chain.upgrades().open().is_none());
}

#[test]
fn a_proposal_must_be_a_newer_working_runtime_and_one_at_a_time() {
    let (mut chain, mut vs) = validator_set(4, 4);

    let tx = propose(&mut vs[0], &chain, GENESIS_RUNTIME);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(reason(&done.txs[0].outcome).contains("not newer"));

    let tx = propose(&mut vs[0], &chain, b"\x7fELF garbage");
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(reason(&done.txs[0].outcome).contains("not a runtime"));

    let tx = propose(&mut vs[0], &chain, V2);
    run_block(&mut chain, &mut vs, vec![tx]);
    let tx = propose(&mut vs[1], &chain, V2);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(reason(&done.txs[0].outcome).contains("already open"));

    let tx = approve(&mut vs[1], &chain, [7; 32]);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(reason(&done.txs[0].outcome).contains("no open runtime proposal"));
}

#[test]
fn an_unapproved_proposal_lapses() {
    // Two seats: the proposer alone is not more than two thirds.
    let (mut chain, mut vs) = validator_set(2, 13);
    let tx = propose(&mut vs[0], &chain, V2);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(matches!(
        done.txs[0].outcome,
        TxOutcome::Proposed {
            approvals: 1,
            needed: 2,
            activates_at: None,
            ..
        }
    ));
    let deadline = done_slot(&chain) + 2 * SLOTS_PER_EPOCH;
    while chain.next_slot() < deadline {
        chain.skip_slot();
    }
    run_block(&mut chain, &mut vs, Vec::new());
    assert!(chain.upgrades().open().is_none(), "it lapsed");

    // The way is clear for a new one.
    let tx = propose(&mut vs[1], &chain, V2);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(matches!(done.txs[0].outcome, TxOutcome::Proposed { .. }));
}

/// The slot of the block just finalized.
fn done_slot(chain: &Chain) -> u64 {
    chain.next_slot() - 1
}

#[test]
fn an_approved_runtime_takes_over_at_its_epoch_and_changes_the_rules() {
    let (mut chain, mut vs) = validator_set(1, 13);
    let hash = runtime_hash(V2);

    // One seat: the proposer's own approval is more than two thirds.
    let tx = propose(&mut vs[0], &chain, V2);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    let at = match done.txs[0].outcome {
        TxOutcome::Proposed {
            activates_at: Some(at),
            ..
        } => at,
        ref other => panic!("{other:?}"),
    };
    assert_eq!(at, 2 * SLOTS_PER_EPOCH);

    // Just before: still version 1, base fee as before.
    while chain.next_slot() < at - 1 {
        chain.skip_slot();
    }
    let to = Address([5; 20]);
    let send = |v: &mut Validator, chain: &Chain| {
        signed(
            v,
            chain,
            Body::Transfer {
                coin: Coin::Native,
                to,
                amount: 1,
            },
        )
    };
    let tx = send(&mut vs[0], &chain);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    assert!(done.upgraded.is_none());
    assert_eq!(done.txs[0].fee, FEE_BASE);

    // At the epoch: version 2 runs the whole block.
    let issued = chain.ledger.issued();
    let tx = send(&mut vs[0], &chain);
    let done = run_block(&mut chain, &mut vs, vec![tx]);
    let upgraded = done.upgraded.clone().expect("the upgrade landed");
    assert_eq!(
        (upgraded.slot, upgraded.hash, upgraded.version),
        (at, hash, 2)
    );
    assert_eq!(chain.runtime().version(), 2);
    assert_eq!(chain.runtime().hash(), hash);
    assert_eq!(done.txs[0].fee, 2 * FEE_BASE, "the new rules apply");
    assert!(matches!(done.txs[0].outcome, TxOutcome::Moved));
    assert!(chain.upgrades().open().is_none());
    assert_eq!(chain.upgrades().history().len(), 1);
    // Rewards still minted, and nothing else created.
    let minted: u128 = done.rewards.iter().map(|r| r.amount).sum();
    assert_eq!(chain.ledger.issued(), issued + minted);
    assert_eq!(chain.fee_cap(&Body::Leave).unwrap(), 0);
    assert_eq!(
        chain
            .fee_cap(&Body::Transfer {
                coin: Coin::Native,
                to,
                amount: 1
            })
            .unwrap(),
        2 * FEE_BASE
    );
}
