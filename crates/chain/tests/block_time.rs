//! Block times: every block carries the time its proposer made it, always
//! later than its parent's, and validators refuse times too far ahead of
//! their own clock. Replaying a journal gives every block the same time.

use qwill_chain::{
    Behavior, Block, Chain, Config, Devnet, Error, Network, SlotResult, Validator,
    MAX_CLOCK_DRIFT_MS,
};

const HEIGHT: u8 = 4;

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

fn block_at(chain: &Chain, time_ms: u64) -> Block {
    let slot = chain.next_slot();
    Block {
        slot,
        parent: chain.head(),
        proposer: chain.leader(slot).unwrap(),
        time_ms,
        state_root: chain.state_root(),
        last_commit: chain.head_votes().to_vec(),
        txs: Vec::new(),
    }
}

fn finalize(chain: &mut Chain, validators: &mut [Validator], block: &Block) -> Result<u64, Error> {
    let id = block.hash();
    let votes: Vec<_> = validators
        .iter_mut()
        .filter_map(|v| v.vote(block.slot, &id))
        .collect();
    chain.finalize(block, &votes).map(|f| f.time_ms)
}

#[test]
fn the_time_is_part_of_the_block_id() {
    let (chain, _) = validator_set();
    assert_ne!(
        block_at(&chain, 1_000).hash(),
        block_at(&chain, 1_001).hash()
    );
}

#[test]
fn a_block_must_be_later_than_its_parent() {
    let (mut chain, mut validators) = validator_set();
    let first = block_at(&chain, 10_000);
    assert_eq!(
        finalize(&mut chain, &mut validators, &first).unwrap(),
        10_000
    );
    assert_eq!(chain.head_time_ms(), 10_000);

    for time in [10_000, 9_999, 0] {
        let block = block_at(&chain, time);
        // Refused before any vote is counted (validators would not sign a
        // second block for the same slot, so no votes are spent here).
        assert!(matches!(
            chain.finalize(&block, &[]),
            Err(Error::TimeNotAfterParent { .. })
        ));
    }
    let later = block_at(&chain, 10_001);
    assert_eq!(
        finalize(&mut chain, &mut validators, &later).unwrap(),
        10_001
    );
}

#[test]
fn validators_refuse_a_time_far_ahead_of_their_clock() {
    let (chain, _) = validator_set();
    let now = 1_000_000;
    assert!(chain
        .check_block_time(&block_at(&chain, now + MAX_CLOCK_DRIFT_MS), now)
        .is_ok());
    assert!(matches!(
        chain.check_block_time(&block_at(&chain, now + MAX_CLOCK_DRIFT_MS + 1), now),
        Err(Error::TimeInFuture { .. })
    ));
    // Overflow-safe at the top of the range.
    assert!(chain
        .check_block_time(&block_at(&chain, u64::MAX), u64::MAX)
        .is_ok());
}

#[test]
fn devnet_blocks_carry_increasing_real_times() {
    let mut devnet = Devnet::new(&Config::default()).unwrap();
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let mut last = 0;
    let mut finals = 0;
    for _ in 0..6 {
        if let SlotResult::Finalized(f) = devnet.step().result {
            assert!(f.time_ms > last, "times must increase");
            assert!(f.time_ms + 1_000 >= before, "times come from the clock");
            last = f.time_ms;
            finals += 1;
        }
    }
    assert!(finals > 0);
    assert_eq!(devnet.chain().head_time_ms(), last);
}
