//! `Chain`: the state of the whole chain, and the rule for moving it forward.
//!
//! ```text
//! ledger     coin balances + transaction numbers
//! contracts     every deployed contract and its storage
//! votekeys   who may vote, with which key, from which slot
//! ```
//!
//! One slot at a time: a leader proposes a block, validators vote on it, and
//! once more than two thirds have voted it is FINAL at once (there is no
//! waiting for confirmations and no fork to wait out). Then its transactions
//! run and the validators who were useful get paid.
//!
//! Dev notes:
//! - **The leader of slot `s` is validator number `s mod n`** in address
//!   order. Simple and fair; not hidden (anyone can see who is next). A real
//!   chain would pick leaders with randomness the leader cannot bias.
//! - **If no block becomes final, the slot is skipped** (`skip_slot`). There
//!   is no retry inside a slot and no leader replacement: the next slot has a
//!   new leader. This keeps the rules tiny.
//! - **A block's transactions are checked by the leader** (`admit`) before
//!   they go in. At `finalize` an invalid one is skipped and reported, which
//!   is lenient; a real chain would treat the whole block as invalid.
//! - **Who may vote is a seat (`seats.rs`) plus a live vote key
//!   (`votekeys.rs`).** The validator set changes only at the start of an epoch. One account is
//!   one seat is one vote, however many nodes it runs.
//! - **Fees are charged around each transaction** (`fees.rs`): reserve the
//!   most it can cost, run it, refund what it did not use, and share what is
//!   left among the slot's validators at the end of the slot.
//! - **What is not here:** networking, a mempool, fork choice, and slashing.
//!   `Chain` is the state machine; the devnet (`devnet.rs`) drives it.

use crate::announce::{self, Verified};
use crate::block::{vote_message, Block, Vote};
use crate::codec::{Put, Reader};
use crate::contracts::Registry;
use crate::error::{Error, Result};
use crate::fees;
use crate::genesis::Genesis;
use crate::hash::Hash;
use crate::ledger::{Coin, Ledger};
use crate::network::{ChainId, Network, Params};
use crate::report::{Finalized, Released, Reward, TxKind, TxOutcome, TxReport};
use crate::rewards::Utility;
use crate::runtime::{status_error, Applied, Runtime, Upgrades, World};
use crate::seats::Seats;
use crate::settings::{BASE_FEE_CEILING, BASE_FEE_FLOOR};
use crate::settings::{
    BLOCK_GAS_LIMIT, JOIN_SLACK, MAINNET_SUPPLY, MAX_CLOCK_DRIFT_MS, MAX_SEATS,
    MAX_SERVED_FOR_POINTS, MAX_TXS_PER_BLOCK, MIN_SEATS, POINTS_PER_TX, POINTS_PROPOSE,
    POINTS_VOTE, QUORUM_DEN, QUORUM_NUM, SLASH_CORRELATED_PERCENT, SLASH_DOUBLE_SIGN_PERCENT,
    SLASH_FINDER_PERCENT, SLOTS_PER_EPOCH,
};
use crate::slashing::{self, Evidence};
use crate::snapshot::SnapshotInfo;
use crate::tx::{Body, SignedTx, Tx};
use crate::votekeys::{Accepted, VoteKeys};
use qwill_contracts::Address;
use qwill_vm::Vm;
use std::collections::{BTreeMap, BTreeSet};

/// A final slot whose rewards wait for the next block, which carries the
/// votes that made it final (`Block::last_commit`).
///
/// Nodes on a network finalize a block as soon as they hold a quorum of
/// votes, and different nodes may hold different quorums. Paying by "the
/// votes I happened to see" would give each a different state. So a slot is
/// paid when the next block names its voters: everyone pays the same ones
/// (as Cosmos does with its `LastCommit`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub slot: u64,
    pub proposer: Address,
    /// Others' fee-paying transactions it served (for points).
    pub served: u64,
    /// Who could vote in that slot.
    pub validators: Vec<Address>,
}

impl Pending {
    /// For the state root and snapshots: 0, or 1 and the fields.
    pub(crate) fn encode(pending: Option<&Self>) -> Vec<u8> {
        let Some(p) = pending else {
            return vec![0];
        };
        let mut put = Put::new()
            .byte(1)
            .u64(p.slot)
            .address(p.proposer)
            .u64(p.served)
            .u32(p.validators.len() as u32);
        for who in &p.validators {
            put = put.address(*who);
        }
        put.finish()
    }

    pub(crate) fn read(reader: &mut Reader) -> Result<Option<Self>> {
        match reader.byte("pending")? {
            0 => Ok(None),
            1 => {
                let slot = reader.u64("pending slot")?;
                let proposer = reader.address("pending proposer")?;
                let served = reader.u64("pending served")?;
                let count = reader.u32("pending validators")?;
                let mut validators = Vec::new();
                for _ in 0..count {
                    validators.push(reader.address("pending validator")?);
                }
                Ok(Some(Self {
                    slot,
                    proposer,
                    served,
                    validators,
                }))
            }
            _ => Err(Error::Malformed("pending")),
        }
    }
}

pub struct Chain {
    pub ledger: Ledger,
    pub contracts: Registry,
    pub votekeys: VoteKeys,
    pub seats: Seats,
    /// Runs the RISC-V contracts that `Body::Deploy` puts on the chain.
    vm: Vm,
    /// The rules that differ between the testnet and the mainnet.
    params: Params,
    /// The id of the genesis this chain began from: with the network, what
    /// every transaction and announcement is signed for (`chain_id`).
    genesis: Hash,
    head: Hash,
    /// The head block's time (0 before the first block).
    head_time_ms: u64,
    next_slot: u64,
    utility: BTreeMap<Address, Utility>,
    /// The rules for fees, transfers and rewards: an RV64IM program kept in
    /// chain state (see `runtime.rs`).
    runtime: Runtime,
    /// The vote on replacing it.
    upgrades: Upgrades,
    /// The state root as the last slot left it (see `state_root`).
    state_root: Hash,
    /// The base fee per gas for the next block (`fees.rs`).
    base_fee: u128,
    /// The last final slot, until the next block pays it.
    pending: Option<Pending>,
    /// The votes that made the head final (the ones counted, in voter
    /// order): what the next block carries as its `last_commit`. Not part of
    /// the state root: any quorum of them would do.
    head_votes: Vec<Vote>,
}

/// The parts of the chain a writing runtime call may touch, borrowed field by
/// field so the runtime itself can be borrowed alongside.
macro_rules! world {
    ($chain:expr, $slot:expr, $sender:expr) => {
        World {
            ledger: &mut $chain.ledger,
            contracts: &mut $chain.contracts,
            vm: &$chain.vm,
            seats: &mut $chain.seats,
            network: $chain.params.network,
            slot: $slot,
            sender: $sender,
        }
    };
}

impl Chain {
    /// Starts a TESTNET chain whose first validators are given by their
    /// first-key announcements (each must go live at slot 0), with nothing
    /// else created. Each founding seat gets its bond created at genesis (a
    /// founding allocation); every later seat pays for its own. For anything
    /// else, build a `Genesis` and use `from_genesis`.
    pub fn new(founders: &[Vec<u8>]) -> Result<Self> {
        Self::from_genesis(&Genesis {
            network: Network::Testnet,
            founders: founders.to_vec(),
            allocations: Vec::new(),
        })
    }

    /// Starts a chain from a genesis. Mainnet is held to its rules here: the
    /// allocations must total EXACTLY `MAINNET_SUPPLY`, each founder's bond
    /// comes out of its own allocation, and the validator set must start with between
    /// `MIN_SEATS` and `MAX_SEATS` founders.
    pub fn from_genesis(genesis: &Genesis) -> Result<Self> {
        let params = genesis.network.params();
        let bad = |why: String| Err(Error::BadGenesis(why));
        if genesis.allocations.iter().any(|a| a.amount == 0) {
            return bad("an allocation of zero".into());
        }
        if genesis.network == Network::Mainnet {
            let total = genesis.allocated(Coin::Native);
            if total != MAINNET_SUPPLY {
                return bad(format!(
                    "mainnet allocations must total exactly {MAINNET_SUPPLY} smallest units \
                     (100,000,000 coins), this genesis creates {total}"
                ));
            }
            if !(MIN_SEATS..=MAX_SEATS).contains(&genesis.founders.len()) {
                return bad(format!(
                    "mainnet needs {MIN_SEATS} to {MAX_SEATS} founders, this genesis has {}",
                    genesis.founders.len()
                ));
            }
        }

        let mut votekeys = VoteKeys::default();
        let mut ledger = Ledger::default();
        let mut seats = Seats::default();
        for allocation in &genesis.allocations {
            ledger.mint_coin(allocation.coin, allocation.who, allocation.amount)?;
        }
        let mut founders = std::collections::BTreeSet::new();
        for bytes in &genesis.founders {
            let founder = votekeys.announce_genesis(genesis.network, bytes)?.account;
            // One account is one seat: a second announcement from it would
            // lock a second bond that no seat records (QW-20).
            if !founders.insert(founder) {
                return bad(format!("founder {founder} is named twice"));
            }
            // Testnet: the bond is created. Mainnet: it comes out of the
            // founder's allocation, so the supply is exactly the allocations.
            if genesis.network != Network::Mainnet {
                ledger.mint(founder, params.seat_bond)?;
            }
            if ledger.lock(founder, params.seat_bond).is_err() {
                return bad(format!(
                    "founder {founder} needs an allocation of at least the seat bond \
                     ({} smallest units) to lock",
                    params.seat_bond
                ));
            }
            seats.open(founder, params.seat_bond, 0);
        }
        let mut contracts = Registry::with_built_ins()?;
        contracts.set_chain(ChainId::new(genesis.network, genesis.id()));
        let mut chain = Self {
            ledger,
            contracts,
            votekeys,
            seats,
            vm: Vm::default(),
            params,
            genesis: genesis.id(),
            // The first block must build on THIS genesis and no other.
            head: genesis.id(),
            head_time_ms: 0,
            next_slot: 0,
            utility: BTreeMap::new(),
            runtime: Runtime::genesis(),
            upgrades: Upgrades::default(),
            state_root: Hash::default(),
            pending: None,
            head_votes: Vec::new(),
            base_fee: BASE_FEE_FLOOR,
        };
        chain.state_root = chain.compute_state_root();
        Ok(chain)
    }

    // ── Snapshots ───────────────────────────────────────────────────────
    /// The whole state as it stands, in one file (see `snapshot.rs`).
    pub fn snapshot(&self) -> Vec<u8> {
        let mut put = Put::new()
            .raw(crate::snapshot::MAGIC)
            .byte(self.params.network.id())
            .raw(&self.genesis)
            .u64(self.next_slot)
            .raw(&self.head)
            .u64(self.head_time_ms)
            .raw(&self.state_root)
            .raw(&Pending::encode(self.pending.as_ref()))
            .u128(self.base_fee)
            .u32(self.head_votes.len() as u32);
        for vote in &self.head_votes {
            put = put.bytes(&vote.encode());
        }
        put = self.ledger.snapshot_write(put);
        put = self.seats.snapshot_write(put);
        put = self.votekeys.snapshot_write(put);
        put = put.u64(self.utility.len() as u64);
        for (who, u) in &self.utility {
            put = put
                .address(*who)
                .u64(u.votes)
                .u64(u.proposals)
                .u64(u.txs_served)
                .u64(u.missed_votes)
                .u64(u.missed_turns)
                .u64(u.points)
                .u128(u.earned)
                .u128(u.earned_fees);
        }
        put = put.bytes(self.runtime.code());
        put = self.upgrades.snapshot_write(put);
        put = self.contracts.snapshot_write(put);
        put.finish()
    }

    /// Rebuilds a chain from `snapshot`, and refuses it unless every part
    /// reads back exactly and the state root it adds up to is the one it
    /// names. Whether that root is the real chain's is the caller's to check
    /// (see `snapshot.rs`).
    pub fn from_snapshot(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(bytes);
        let info = SnapshotInfo::read(&mut reader)?;
        let pending = Pending::read(&mut reader)?;
        let base_fee = reader.u128("base fee")?;
        if !(BASE_FEE_FLOOR..=BASE_FEE_CEILING).contains(&base_fee) {
            return Err(Error::BadSnapshot("a base fee out of bounds".into()));
        }
        let mut head_votes = Vec::new();
        for _ in 0..reader.u32("number of head votes")? {
            head_votes.push(Vote::decode(&reader.bytes("head vote")?)?);
        }
        let ledger = Ledger::snapshot_read(&mut reader)?;
        let seats = Seats::snapshot_read(&mut reader)?;
        let votekeys = VoteKeys::snapshot_read(&mut reader)?;
        let count = reader.u64("number of utility records")?;
        let mut utility = BTreeMap::new();
        for _ in 0..count {
            let who = reader.address("validator")?;
            let record = Utility {
                votes: reader.u64("votes")?,
                proposals: reader.u64("proposals")?,
                txs_served: reader.u64("transactions served")?,
                missed_votes: reader.u64("missed votes")?,
                missed_turns: reader.u64("missed turns")?,
                points: reader.u64("points")?,
                earned: reader.u128("earned")?,
                earned_fees: reader.u128("earned fees")?,
            };
            if utility.insert(who, record).is_some() {
                return Err(Error::Malformed("a utility record given twice"));
            }
        }
        let runtime = Runtime::load(&reader.bytes("runtime")?)?;
        let upgrades = Upgrades::snapshot_read(&mut reader)?;
        let vm = Vm::default();
        let mut contracts = Registry::with_built_ins()?;
        contracts.set_chain(ChainId::new(info.network, info.genesis));
        contracts.snapshot_read(&vm, &mut reader)?;
        reader.finish("snapshot (extra bytes at the end)")?;

        let mut chain = Self {
            ledger,
            contracts,
            votekeys,
            seats,
            vm,
            params: info.network.params(),
            genesis: info.genesis,
            head: info.head,
            head_time_ms: info.head_time_ms,
            next_slot: info.next_slot,
            utility,
            runtime,
            upgrades,
            state_root: Hash::default(),
            pending,
            head_votes,
            base_fee,
        };
        chain.state_root = chain.compute_state_root();
        if chain.state_root != info.state_root {
            return Err(Error::BadSnapshot(
                "its contents do not add up to the state root it names".into(),
            ));
        }
        Ok(chain)
    }

    // ── The state root ──────────────────────────────────────────────────
    /// The root of everything the chain holds, as the last slot left it: what
    /// the next block must name (`Block::state_root`). See `state_sections`.
    pub fn state_root(&self) -> Hash {
        self.state_root
    }

    /// Every part of the chain's state, as named sections of sorted leaves.
    /// The state root is the Merkle root (`merkle.rs`) over the sections'
    /// own roots, keyed by name:
    ///
    /// | Section     | Key                 | Value |
    /// |-------------|---------------------|-------|
    /// | `chain`     | `genesis`, `head`, `head_time`, `issued`, `next_slot` | the value |
    /// | `codes`     | code hash           | 0 built in, 1 RISC-V |
    /// | `contracts` | address             | `node_hash(code hash, storage root)` |
    /// | `ledger`    | address             | balance (16), nonce (8) |
    /// | `runtime`   | `hash`, `version`   | the runtime in force |
    /// | `seats`     | address             | bond, first slot, leaving slot |
    /// | `upgrades`  | `open`, `past/N`, `rest/ADDR` | the upgrade vote |
    /// | `utility`   | address             | the validator's counters |
    /// | `votekeys`  | address             | announcement number, keys |
    ///
    /// Numbers are big-endian. A section is rebuilt each slot except
    /// contract storage, whose roots are kept until written (`Registry::
    /// contract_root`), so a slot's cost grows with accounts and validators,
    /// not with storage.
    fn state_sections(&self) -> Vec<(&'static str, Leaves)> {
        let chain = vec![
            (b"base_fee".to_vec(), self.base_fee.to_be_bytes().to_vec()),
            (b"genesis".to_vec(), self.genesis.to_vec()),
            (b"head".to_vec(), self.head.to_vec()),
            (
                b"head_time".to_vec(),
                self.head_time_ms.to_be_bytes().to_vec(),
            ),
            (
                b"issued".to_vec(),
                self.ledger.issued().to_be_bytes().to_vec(),
            ),
            (b"next_slot".to_vec(), self.next_slot.to_be_bytes().to_vec()),
            (b"pending".to_vec(), Pending::encode(self.pending.as_ref())),
        ];
        let runtime = vec![
            (b"hash".to_vec(), self.runtime.hash().to_vec()),
            (
                b"version".to_vec(),
                self.runtime.version().to_be_bytes().to_vec(),
            ),
        ];
        let utility = self
            .utility
            .iter()
            .map(|(who, u)| {
                let mut v = Vec::with_capacity(80);
                for n in [
                    u.votes,
                    u.proposals,
                    u.txs_served,
                    u.missed_votes,
                    u.missed_turns,
                    u.points,
                ] {
                    v.extend_from_slice(&n.to_be_bytes());
                }
                v.extend_from_slice(&u.earned.to_be_bytes());
                v.extend_from_slice(&u.earned_fees.to_be_bytes());
                (who.0.to_vec(), v)
            })
            .collect();
        vec![
            ("chain", chain),
            ("codes", self.contracts.code_leaves()),
            ("contracts", self.contracts.contract_leaves()),
            ("ledger", self.ledger.state_leaves()),
            ("runtime", runtime),
            ("seats", self.seats.state_leaves()),
            ("upgrades", self.upgrades.state_leaves()),
            ("utility", utility),
            ("votekeys", self.votekeys.state_leaves()),
        ]
    }

    fn section_roots(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.state_sections()
            .iter()
            .map(|(name, leaves)| {
                (
                    name.as_bytes().to_vec(),
                    crate::merkle::root(leaves).to_vec(),
                )
            })
            .collect()
    }

    fn compute_state_root(&self) -> Hash {
        crate::merkle::root(&self.section_roots())
    }

    /// Proves what `key` holds in `section` (see `state_sections`) under
    /// `state_root()`; for a contract, with `storage`, what that key holds
    /// in its storage too. `None` if the section does not exist (or, for
    /// `storage`, the contract does not).
    pub fn prove(&self, section: &str, key: &[u8], storage: Option<&[u8]>) -> Option<StateProof> {
        let sections = self.state_sections();
        let leaves = &sections.iter().find(|(name, _)| *name == section)?.1;
        let roots = self.section_roots();
        let (_, section_proof) = crate::merkle::prove(&roots, section.as_bytes());
        let (value, proof) = crate::merkle::prove(leaves, key);
        let storage = match storage {
            None => None,
            Some(skey) => {
                if section != "contracts" {
                    return None;
                }
                let address = Address::from_slice(key)?;
                let (code, root, value, proof) = self.contracts.prove_storage(address, skey)?;
                Some(StorageProof {
                    code,
                    root,
                    key: skey.to_vec(),
                    value,
                    proof,
                })
            }
        };
        Some(StateProof {
            section: section.to_string(),
            section_root: crate::merkle::root(leaves),
            section_proof,
            key: key.to_vec(),
            value,
            proof,
            storage,
        })
    }

    // ── Reading ─────────────────────────────────────────────────────────
    /// Which network this chain is.
    pub fn network(&self) -> Network {
        self.params.network
    }

    /// What signatures on this chain are for: its network and genesis id.
    pub fn chain_id(&self) -> ChainId {
        ChainId::new(self.params.network, self.genesis)
    }

    /// The rules that differ between networks.
    pub fn params(&self) -> &Params {
        &self.params
    }

    /// The slot the chain is waiting to fill.
    pub fn next_slot(&self) -> u64 {
        self.next_slot
    }

    /// The id of the last final block.
    pub fn head(&self) -> Hash {
        self.head
    }

    /// Who may vote at `slot`: a seat that has not left, with a live vote key.
    pub fn validators(&self, slot: u64) -> Vec<Address> {
        self.votekeys
            .validators_at(slot)
            .into_iter()
            .filter(|who| self.seats.active_at(*who, slot))
            .collect()
    }

    /// Who proposes at `slot`. `None` if nobody can vote then.
    pub fn leader(&self, slot: u64) -> Option<Address> {
        let validators = self.validators(slot);
        let index = usize::try_from(slot % validators.len().max(1) as u64).ok()?;
        validators.get(index).copied()
    }

    /// Votes needed to finalize with `validators` voters: more than 2/3.
    /// One account is one vote, whatever it holds and however many nodes it runs
    /// (see `settings.rs`).
    pub fn quorum(validators: usize) -> usize {
        validators * QUORUM_NUM / QUORUM_DEN + 1
    }

    /// Everyone's running record, in address order.
    pub fn utility(&self) -> &BTreeMap<Address, Utility> {
        &self.utility
    }

    /// The runtime in force.
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// The runtime upgrade vote: the open proposal, and past activations.
    pub fn upgrades(&self) -> &Upgrades {
        &self.upgrades
    }

    /// The most `body` can cost under the runtime in force, paying the
    /// current base fee (and no tip).
    pub fn fee_cap(&self, body: &Body) -> Result<u128> {
        self.fee_cap_at(body, self.base_fee)
    }

    /// The most `body` can cost at `max_fee` per gas: what a sender must
    /// hold to send it with that maximum.
    pub fn fee_cap_at(&self, body: &Body, max_fee: u128) -> Result<u128> {
        // Governance is priced by the node, not the runtime (QW-03).
        if matches!(
            body,
            Body::ProposeRuntime { .. } | Body::ApproveRuntime { .. }
        ) {
            return Ok(fees::cap(body));
        }
        self.runtime
            .fee_cap(&self.ledger, self.params.network, &body.encode(), max_fee)
    }

    /// The base fee per gas the next block charges (`fees.rs`).
    pub fn base_fee(&self) -> u128 {
        self.base_fee
    }

    /// The prices `tx` runs at in the next block.
    fn price_of(&self, tx: &SignedTx) -> qwill_runtime_api::Price {
        let caps = tx.caps();
        qwill_runtime_api::Price {
            base_fee: self.base_fee,
            max_fee: caps.max_fee_per_gas,
            tip: caps.tip_per_gas,
        }
    }

    /// The runtime's numbers at `slot` with `seats` seats: fees and reward.
    pub fn runtime_params(&self, slot: u64, seats: u32) -> Result<qwill_runtime_api::Params> {
        self.runtime
            .params(&self.ledger, self.params.network, slot, seats)
    }

    // ── Building blocks ─────────────────────────────────────────────────
    /// Checks a transaction could go in a block at `slot`. `nonces` tracks the
    /// transaction numbers already used by earlier transactions in the SAME
    /// block, so one sender can put several in a row.
    pub fn admit(&self, slot: u64, tx: &Tx, nonces: &mut BTreeMap<Address, u64>) -> Result<()> {
        match tx {
            Tx::Signed(signed) => {
                let sender = signed.sender(self.chain_id())?;
                let expected = nonces
                    .get(&sender)
                    .copied()
                    .unwrap_or_else(|| self.ledger.nonce(sender));
                if signed.nonce != expected {
                    return Err(Error::BadNonce {
                        expected,
                        got: signed.nonce,
                    });
                }
                // Each transaction is checked against the balance as it is now,
                // not after the ones before it in the same block. A sender that
                // cannot actually afford several is refused again when the
                // block runs (`apply_signed`), which costs the block a slot
                // in its list but never breaks a rule.
                self.precheck(slot, sender, signed)?;
                nonces.insert(sender, expected + 1);
                Ok(())
            }
            Tx::Announce(bytes) => {
                let verified = self.votekeys.check(self.chain_id(), slot, bytes)?;
                if !self.seats.holds(verified.account) {
                    self.check_application(slot, &verified)?;
                }
                Ok(())
            }
            Tx::Evidence(evidence) => self.check_evidence(slot, evidence),
        }
    }

    /// Whether `evidence` would slash someone in a block at `slot`: two
    /// genuine votes from one seat for two blocks in an earlier slot it could
    /// vote in, and the seat not slashed yet (`slashing.rs`).
    pub fn check_evidence(&self, slot: u64, evidence: &Evidence) -> Result<()> {
        evidence.well_formed()?;
        let (offender, offense) = (evidence.offender(), evidence.slot());
        if offense >= slot {
            return Err(Error::BadEvidence("the votes are not from an earlier slot"));
        }
        let seat = self.seats.get(offender).ok_or(Error::NoSeat(offender))?;
        if seat.slashed_at.is_some() {
            return Err(Error::AlreadySlashed(offender));
        }
        if !self.seats.active_at(offender, offense) {
            return Err(Error::BadEvidence("the seat could not vote in that slot"));
        }
        for vote in [&evidence.a, &evidence.b] {
            self.votekeys.verify_vote(
                offender,
                offense,
                &vote_message(offender, offense, &vote.block),
                &vote.signature,
            )?;
        }
        Ok(())
    }

    /// Whether a signed transaction may go into a block at `slot`: the
    /// node's own rules first, then the fee. Used by block admission and by
    /// the node's mempool, so a transaction that would be refused never takes
    /// a block slot or a journal line.
    pub fn precheck(&self, slot: u64, sender: Address, tx: &SignedTx) -> Result<()> {
        let body = &tx.body;
        match body {
            // Free, so only a seat that can actually leave may send one
            // (QW-07).
            Body::Leave => self.seats.check_exit(sender)?,
            // Governance is the node's, never the runtime's (QW-03): only a
            // validator voting at `slot` takes part, and the fee is the
            // node's own price list.
            Body::ProposeRuntime { .. } | Body::ApproveRuntime { .. } => {
                if !self.validators(slot).contains(&sender) {
                    return Err(Error::UpgradeRefused(
                        "only a validator with a live vote key takes part in upgrades".into(),
                    ));
                }
                let need = fees::cap(body);
                let have = self.ledger.balance(sender);
                if have < need {
                    return Err(Error::CannotPayFee { have, need });
                }
                return Ok(());
            }
            _ => {}
        }
        self.runtime.check(
            &self.ledger,
            self.params.network,
            sender,
            self.price_of(tx),
            &body.encode(),
        )
    }

    /// The node's rules that don't depend on the fee, checked when a block
    /// runs (the fee is checked there by the runtime itself).
    fn precheck_rules(&self, sender: Address, body: &Body) -> Result<()> {
        match body {
            Body::Leave => self.seats.check_exit(sender),
            _ => Ok(()),
        }
    }

    /// Runs a runtime proposal or approval entirely in the node: nonce, fee
    /// (fixed by the node, paid into the fee pool even if the vote is
    /// refused), then the vote. A runtime, broken or hostile, has no say in
    /// its own replacement.
    fn apply_governance(
        &mut self,
        slot: u64,
        sender: Address,
        tx: &SignedTx,
        kind: TxKind,
    ) -> TxReport {
        let report = |outcome, fee| TxReport {
            id: Hash::default(),
            sender: Some(sender),
            kind: kind.clone(),
            outcome,
            fee,
            burned: 0,
            tip: 0,
            calls: Vec::new(),
        };
        let refuse = |error: Error| {
            report(
                TxOutcome::Rejected {
                    reason: error.to_string(),
                },
                0,
            )
        };
        if let Err(error) = self.precheck(slot, sender, tx) {
            return refuse(error);
        }
        let expected = self.ledger.nonce(sender);
        if tx.nonce != expected {
            return refuse(Error::BadNonce {
                expected,
                got: tx.nonce,
            });
        }
        let fee = fees::cap(&tx.body);
        if let Err(error) = self.ledger.transfer(sender, fees::FEE_POOL, fee) {
            return refuse(error);
        }
        self.ledger
            .use_nonce(sender, tx.nonce)
            .expect("the number was just checked");
        let voters: BTreeSet<Address> = self.validators(slot).into_iter().collect();
        let network = self.params.network;
        let result = match &tx.body {
            Body::ProposeRuntime { code } => {
                self.upgrades
                    .propose(sender, code, self.runtime.version(), &voters, slot, network)
            }
            Body::ApproveRuntime { hash } => self.upgrades.approve(sender, *hash, &voters, slot),
            _ => unreachable!("only governance bodies come here"),
        };
        let outcome = result.unwrap_or_else(|error| TxOutcome::Failed {
            reason: error.to_string(),
            gas_used: 0,
        });
        report(outcome, fee)
    }

    /// Whether an account without a seat may apply for one with this first
    /// key: it must go live at the start of an epoch, there must be room, and the
    /// account must hold the bond.
    fn check_application(&self, slot: u64, verified: &Verified) -> Result<()> {
        self.seats.check_join(verified.activation_slot)?;
        // A seat must start voting at the next epoch it can reach, not one
        // far off: a bonded seat that never votes would still count toward
        // MAX_SEATS (QW-01).
        let latest = slot.saturating_add(SLOTS_PER_EPOCH + JOIN_SLACK);
        if verified.activation_slot > latest {
            return Err(Error::JoinTooLate {
                first_slot: verified.activation_slot,
                latest,
            });
        }
        let have = self.ledger.balance(verified.account);
        let need = self.params.seat_bond;
        if have < need {
            return Err(Error::InsufficientFunds { have, need });
        }
        Ok(())
    }

    // ── Moving forward ──────────────────────────────────────────────────
    /// Makes `block` final if enough valid votes back it, runs its
    /// transactions, and pays the validators. Nothing changes if it fails.
    pub fn finalize(&mut self, block: &Block, votes: &[Vote]) -> Result<Finalized> {
        self.finalize_checked(block, votes, true)
    }

    /// `finalize` for a devnet's own blocks, whose parent votes it checked
    /// itself when it counted them.
    pub(crate) fn finalize_own(&mut self, block: &Block, votes: &[Vote]) -> Result<Finalized> {
        self.finalize_checked(block, votes, false)
    }

    fn finalize_checked(
        &mut self,
        block: &Block,
        votes: &[Vote],
        verify_last_commit: bool,
    ) -> Result<Finalized> {
        let slot = block.slot;
        self.check_place(block, verify_last_commit)?;

        // Count only votes that check out: right block, a validator, once each,
        // and a real signature from that validator's vote key for this slot.
        // The signed message names the voter, so a signature cannot be reused
        // by another account (see `block.rs`). Votes are counted per ACCOUNT:
        // a second vote from the same account, from whatever machine, is a
        // bad vote.
        let validators = self.validators(slot);
        let block_id = block.hash();
        let (voters, bad_votes) = self.count_votes(block, &block_id, &validators, votes);
        let done = self.seal(block, block_id, &validators, voters, bad_votes)?;
        let mut kept: Vec<Vote> = votes
            .iter()
            .filter(|v| v.slot == slot && v.block == block_id && done.voters.contains(&v.voter))
            .cloned()
            .collect();
        kept.sort_by_key(|v| v.voter);
        kept.dedup_by_key(|v| v.voter);
        self.head_votes = kept;
        Ok(done)
    }

    /// The votes that made the head final, for the next block's
    /// `last_commit`. After a journal replay they carry no signatures.
    pub fn head_votes(&self) -> &[Vote] {
        &self.head_votes
    }

    // ── Blocks from the network ─────────────────────────────────────────
    // A networked node only moves its chain when a block is final, and a
    // slot nobody finalized is skipped only when a later block shows it was
    // (its slot is past the next one). So every node applies the same skips
    // at the same place, however late it heard of them.

    /// Runs `f` on the chain as it would be with every slot before `slot`
    /// skipped, then puts it back.
    fn with_skips_to<T>(&mut self, slot: u64, f: impl FnOnce(&mut Self) -> T) -> T {
        if slot <= self.next_slot {
            return f(self);
        }
        let saved = (self.utility.clone(), self.next_slot, self.state_root);
        while self.next_slot < slot {
            if let Some(leader) = self.leader(self.next_slot) {
                self.utility.entry(leader).or_default().missed_turns += 1;
            }
            self.next_slot += 1;
        }
        self.state_root = self.compute_state_root();
        let out = f(self);
        (self.utility, self.next_slot, self.state_root) = saved;
        out
    }

    /// The state root a block at `slot` must name: the state as it stands,
    /// with the slots before it skipped.
    pub fn state_root_for(&mut self, slot: u64) -> Hash {
        self.with_skips_to(slot, |chain| chain.state_root)
    }

    /// What a validator checks before voting for a block from the network:
    /// it builds on the head, at a slot not filled yet, from that slot's
    /// leader, naming the right state root once the slots in between are
    /// skipped. Changes nothing.
    pub fn check_proposal(&mut self, block: &Block) -> Result<()> {
        if block.slot < self.next_slot {
            return Err(Error::WrongSlot {
                expected: self.next_slot,
                got: block.slot,
            });
        }
        self.with_skips_to(block.slot, |chain| chain.check_place(block, true))
    }

    /// Makes a block from the network final, skipping the slots before it
    /// that nothing filled. Everything is checked first (the block's place
    /// and a quorum of good votes), so nothing changes if it fails. Returns
    /// the leaders of the skipped slots, and the block's report.
    pub fn finalize_after_gap(
        &mut self,
        block: &Block,
        votes: &[Vote],
    ) -> Result<(Vec<Option<Address>>, Finalized)> {
        if block.slot < self.next_slot {
            return Err(Error::WrongSlot {
                expected: self.next_slot,
                got: block.slot,
            });
        }
        self.with_skips_to(block.slot, |chain| -> Result<()> {
            chain.check_place(block, true)?;
            let validators = chain.validators(block.slot);
            let (voters, _) = chain.count_votes(block, &block.hash(), &validators, votes);
            let need = Self::quorum(validators.len());
            if voters.len() < need {
                return Err(Error::NoQuorum {
                    have: voters.len(),
                    need,
                });
            }
            Ok(())
        })?;
        let mut skipped = Vec::new();
        while self.next_slot < block.slot {
            skipped.push(self.skip_slot());
        }
        let done = self.finalize(block, votes)?;
        Ok((skipped, done))
    }

    /// The votes that count for `block` (right slot and block, a validator,
    /// once each, a good signature), and how many did not.
    fn count_votes(
        &self,
        block: &Block,
        block_id: &Hash,
        validators: &[Address],
        votes: &[Vote],
    ) -> (BTreeSet<Address>, usize) {
        let slot = block.slot;
        let mut voters = BTreeSet::new();
        let mut bad_votes = 0;
        for vote in votes {
            let good = vote.slot == slot
                && vote.block == *block_id
                && validators.contains(&vote.voter)
                && !voters.contains(&vote.voter)
                && self
                    .votekeys
                    .verify_vote(
                        vote.voter,
                        slot,
                        &vote_message(vote.voter, slot, block_id),
                        &vote.signature,
                    )
                    .is_ok();
            if good {
                voters.insert(vote.voter);
            } else {
                bad_votes += 1;
            }
        }
        (voters, bad_votes)
    }

    /// Finalizes a block whose votes were already checked when it was first
    /// played: `voters` are taken as they are, with no signatures.
    ///
    /// **Only for a node replaying its own journal** (see `Devnet::replay`).
    /// The journal is written by this node as it finalizes blocks, so every
    /// vote in it was checked once already. Anything that arrives from
    /// outside must go through `finalize`.
    pub(crate) fn finalize_trusted(
        &mut self,
        block: &Block,
        voters: &BTreeSet<Address>,
    ) -> Result<Finalized> {
        self.check_place(block, false)?;
        let validators = self.validators(block.slot);
        let voters: BTreeSet<Address> = voters
            .iter()
            .copied()
            .filter(|who| validators.contains(who))
            .collect();
        let id = block.hash();
        let done = self.seal(block, id, &validators, voters, 0)?;
        self.head_votes = done
            .voters
            .iter()
            .map(|voter| Vote {
                voter: *voter,
                slot: block.slot,
                block: id,
                signature: Vec::new(),
            })
            .collect();
        Ok(done)
    }

    /// The head block's time (milliseconds since 1970; 0 before any block).
    pub fn head_time_ms(&self) -> u64 {
        self.head_time_ms
    }

    /// What a validator checks before voting, beyond `finalize`'s rules: the
    /// block's time is not more than `MAX_CLOCK_DRIFT_MS` past `now_ms`, its
    /// own clock. Not part of `finalize`, which must give the same answer on
    /// every machine and on replay.
    pub fn check_block_time(&self, block: &Block, now_ms: u64) -> Result<()> {
        if block.time_ms > now_ms.saturating_add(MAX_CLOCK_DRIFT_MS) {
            return Err(Error::TimeInFuture {
                got: block.time_ms,
                now: now_ms,
                drift: MAX_CLOCK_DRIFT_MS,
            });
        }
        Ok(())
    }

    /// The votes `block` carries for its parent (`last_commit`): for the
    /// slot waiting to be paid, for the head, from that slot's validators,
    /// in address order, a quorum of them, each signature good (unless
    /// `verify` is off: a journal replay, whose votes were checked when it
    /// was first played). Returns the voters.
    fn check_last_commit(&self, block: &Block, verify: bool) -> Result<BTreeSet<Address>> {
        let Some(pending) = &self.pending else {
            if !block.last_commit.is_empty() {
                return Err(Error::BadLastCommit(
                    "votes for a parent with nothing to pay",
                ));
            }
            return Ok(BTreeSet::new());
        };
        let mut voters = BTreeSet::new();
        let mut last: Option<Address> = None;
        for vote in &block.last_commit {
            if vote.slot != pending.slot || vote.block != self.head {
                return Err(Error::BadLastCommit("a vote for another block"));
            }
            if !pending.validators.contains(&vote.voter) {
                return Err(Error::BadLastCommit(
                    "a vote from outside the validator set",
                ));
            }
            if last.is_some_and(|l| l >= vote.voter) {
                return Err(Error::BadLastCommit("votes out of order or repeated"));
            }
            last = Some(vote.voter);
            if verify {
                self.votekeys
                    .verify_vote(
                        vote.voter,
                        vote.slot,
                        &vote_message(vote.voter, vote.slot, &vote.block),
                        &vote.signature,
                    )
                    .map_err(|_| Error::BadLastCommit("a vote whose signature does not check"))?;
            }
            voters.insert(vote.voter);
        }
        let need = Self::quorum(pending.validators.len());
        if voters.len() < need {
            return Err(Error::BadLastCommit("fewer votes than a quorum"));
        }
        Ok(voters)
    }

    /// The slot whose rewards wait for the next block (see `Pending`).
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// The checks that do not depend on this block's votes: the right slot,
    /// on top of the head, from this slot's leader, carrying a quorum of
    /// votes for its parent.
    fn check_place(&self, block: &Block, verify: bool) -> Result<()> {
        let slot = block.slot;
        if slot != self.next_slot {
            return Err(Error::WrongSlot {
                expected: self.next_slot,
                got: slot,
            });
        }
        if block.parent != self.head {
            return Err(Error::WrongParent);
        }
        if block.state_root != self.state_root {
            return Err(Error::WrongStateRoot);
        }
        if block.time_ms <= self.head_time_ms {
            return Err(Error::TimeNotAfterParent {
                got: block.time_ms,
                parent: self.head_time_ms,
            });
        }
        if block.txs.len() > MAX_TXS_PER_BLOCK {
            return Err(Error::BlockTooBig("too many transactions"));
        }
        if block_gas(&block.txs) > BLOCK_GAS_LIMIT {
            return Err(Error::BlockTooBig("asks for more gas than a block holds"));
        }
        let leader = self
            .leader(slot)
            .ok_or(Error::NoQuorum { have: 0, need: 1 })?;
        if block.proposer != leader {
            return Err(Error::WrongProposer {
                slot,
                expected: leader,
                got: block.proposer,
            });
        }
        self.check_last_commit(block, verify)?;
        Ok(())
    }

    /// With the voters known: check the quorum, run the transactions, pay.
    fn seal(
        &mut self,
        block: &Block,
        block_id: Hash,
        validators: &[Address],
        voters: BTreeSet<Address>,
        bad_votes: usize,
    ) -> Result<Finalized> {
        let slot = block.slot;
        let quorum = Self::quorum(validators.len());
        if voters.len() < quorum {
            return Err(Error::NoQuorum {
                have: voters.len(),
                need: quorum,
            });
        }

        // Final. First the parent's slot is paid, now that this block says
        // who voted for it (see `Pending`).
        let paid_voters: BTreeSet<Address> =
            block.last_commit.iter().map(|vote| vote.voter).collect();
        let (paid_slot, rewards) = match self.pending.take() {
            Some(pending) => {
                let absent: Vec<Address> = pending
                    .validators
                    .iter()
                    .copied()
                    .filter(|who| !paid_voters.contains(who))
                    .collect();
                let rewards = self.pay(
                    pending.slot,
                    pending.validators.len(),
                    pending.proposer,
                    &paid_voters,
                    pending.served,
                )?;
                self.record(
                    pending.proposer,
                    &paid_voters,
                    &absent,
                    pending.served,
                    &rewards,
                );
                (Some(pending.slot), rewards)
            }
            None => (None, Vec::new()),
        };

        // A runtime whose epoch has come takes over next, so the whole block
        // runs under it. Then run the transactions.
        self.upgrades.expire(slot);
        let upgraded = self.upgrades.due(slot).map(|runtime| {
            self.runtime = runtime;
            self.upgrades
                .history()
                .last()
                .cloned()
                .expect("just recorded")
        });
        let txs: Vec<TxReport> = block
            .txs
            .iter()
            .map(|tx| self.apply(slot, block.proposer, tx))
            .collect();
        let gas_used = txs.iter().map(|tx| gas_of(&tx.outcome)).sum();
        let fees: u128 = txs.iter().map(|tx| tx.fee).sum();
        // The base fee this block charged, and the next one's (`fees.rs`).
        let base_fee = self.base_fee;
        self.base_fee = fees::next_base_fee(base_fee, fees::fullness_ppm(gas_used, txs.len()));
        // Points for serving transactions count only others' transactions
        // that paid a fee, and stop at `MAX_SERVED_FOR_POINTS`: a proposer
        // padding its own block used to take most of the slot's reward
        // (QW-12).
        let served = (txs
            .iter()
            .filter(|tx| matches!(tx.outcome, TxOutcome::Ok { .. } | TxOutcome::Moved))
            .filter(|tx| tx.fee > 0 && tx.sender.is_some_and(|who| who != block.proposer))
            .count() as u64)
            .min(MAX_SERVED_FOR_POINTS);

        let absent: Vec<Address> = validators
            .iter()
            .copied()
            .filter(|who| !voters.contains(who))
            .collect();
        self.pending = Some(Pending {
            slot,
            proposer: block.proposer,
            served,
            validators: validators.to_vec(),
        });

        self.head = block_id;
        self.head_time_ms = block.time_ms;
        self.next_slot = slot + 1;
        let released = self.release_bonds()?;
        self.state_root = self.compute_state_root();
        Ok(Finalized {
            block: block_id,
            time_ms: block.time_ms,
            state_root: block.state_root,
            parent: block.parent,
            proposer: block.proposer,
            voters: voters.into_iter().collect(),
            absent,
            bad_votes,
            quorum,
            txs,
            gas_used,
            fees,
            base_fee,
            rewards,
            paid_slot,
            paid_voters: paid_voters.into_iter().collect(),
            released,
            upgraded,
        })
    }

    /// Gives back the bond of every seat that has stopped voting (see
    /// `Seats::release_due`). Runs after each final block, so a skipped slot
    /// only delays a release until the next final one.
    fn release_bonds(&mut self) -> Result<Vec<Released>> {
        let mut released = Vec::new();
        for (who, amount) in self.seats.release_due(self.next_slot) {
            self.ledger.unlock(who, amount)?;
            released.push(Released { who, amount });
        }
        Ok(released)
    }

    /// Gives up on the current slot: no block, no rewards. The leader's missed
    /// turn is recorded. Returns who was supposed to lead.
    pub fn skip_slot(&mut self) -> Option<Address> {
        let leader = self.leader(self.next_slot);
        if let Some(leader) = leader {
            self.utility.entry(leader).or_default().missed_turns += 1;
        }
        self.next_slot += 1;
        self.state_root = self.compute_state_root();
        leader
    }

    // ── Internals ───────────────────────────────────────────────────────
    /// Runs one transaction. Never fails the block: the result says what
    /// happened.
    fn apply(&mut self, slot: u64, proposer: Address, tx: &Tx) -> TxReport {
        let mut report = match tx {
            Tx::Announce(bytes) => self.apply_announce(slot, bytes),
            Tx::Evidence(evidence) => self.apply_evidence(slot, proposer, evidence),
            Tx::Signed(signed) => self.apply_signed(slot, proposer, signed),
        };
        report.id = tx.id();
        report
    }

    fn apply_evidence(&mut self, slot: u64, proposer: Address, evidence: &Evidence) -> TxReport {
        let outcome = self
            .slash(slot, proposer, evidence)
            .unwrap_or_else(|error| TxOutcome::Rejected {
                reason: error.to_string(),
            });
        TxReport {
            id: Hash::default(),
            sender: None,
            kind: TxKind::Evidence {
                offender: evidence.offender(),
                slot: evidence.slot(),
            },
            outcome,
            fee: 0,
            burned: 0,
            tip: 0,
            calls: Vec::new(),
        }
    }

    /// Slashes the seat `evidence` is against (see `slashing.rs`). Every
    /// check comes first, so nothing changes if it fails.
    fn slash(&mut self, slot: u64, proposer: Address, evidence: &Evidence) -> Result<TxOutcome> {
        self.check_evidence(slot, evidence)?;
        let (offender, offense) = (evidence.offender(), evidence.slot());
        // Counted before the slash: the offender is in the set it was caught in.
        let seats_then = self.validators(offense).len();
        let taken = self
            .seats
            .slash(offender, offense, slot, SLASH_DOUBLE_SIGN_PERCENT)?;
        let paid = slashing::percent_of(taken, SLASH_FINDER_PERCENT);
        let burned = taken - paid;
        self.ledger.unlock(proposer, paid)?;
        self.ledger.retire(burned)?;

        // More than a third caught within one window is an attack on
        // finality: each of them loses the rest of its bond, all burned.
        let near = self.seats.slashed_near(offense);
        let mut correlated = Vec::new();
        if near.len() * 3 > seats_then {
            for (who, _) in near {
                let more = self.seats.take(who, SLASH_CORRELATED_PERCENT);
                if more > 0 {
                    self.ledger.retire(more)?;
                    correlated.push((who, more));
                }
            }
        }
        let leaves_at = self
            .seats
            .get(offender)
            .and_then(|seat| seat.leaves_at)
            .unwrap_or(slot);
        Ok(TxOutcome::Slashed {
            offender,
            taken,
            paid,
            burned,
            leaves_at,
            correlated,
        })
    }

    fn apply_announce(&mut self, slot: u64, bytes: &[u8]) -> TxReport {
        let sender = announce::verify(self.chain_id(), bytes)
            .ok()
            .map(|v| v.account);
        let outcome = match self.accept_announcement(slot, bytes) {
            Ok((done, opened_seat)) => TxOutcome::Announced {
                first_slot: done.first_slot,
                joined: opened_seat,
            },
            Err(error) => TxOutcome::Rejected {
                reason: error.to_string(),
            },
        };
        TxReport {
            id: Hash::default(),
            sender,
            kind: TxKind::Announce,
            outcome,
            fee: 0,
            burned: 0,
            tip: 0,
            calls: Vec::new(),
        }
    }

    /// Accepts a vote-key announcement. From an account that holds a seat it
    /// is a rotation. From one that does not, it is an application: the seat
    /// opens and the bond is locked. Returns whether a seat opened.
    fn accept_announcement(&mut self, slot: u64, bytes: &[u8]) -> Result<(Accepted, bool)> {
        let verified = self.votekeys.check(self.chain_id(), slot, bytes)?;
        let applying = !self.seats.holds(verified.account);
        if applying {
            self.check_application(slot, &verified)?;
        } else if let Some(seat) = self.seats.get(verified.account) {
            // A seat whose first key is not live yet may not replace it: that
            // would let it start voting mid-epoch (QW-18).
            if seat.joins_at > slot {
                return Err(Error::SeatNotLiveYet {
                    joins_at: seat.joins_at,
                });
            }
        }
        // Everything was checked above, so neither step below can fail
        // halfway and leave a key without a bond.
        let done = self.votekeys.announce(self.chain_id(), slot, bytes)?;
        if applying {
            let bond = self.params.seat_bond;
            self.ledger.lock(done.account, bond)?;
            self.seats.open(done.account, bond, done.first_slot);
        }
        Ok((done, applying))
    }

    fn apply_signed(&mut self, slot: u64, proposer: Address, tx: &SignedTx) -> TxReport {
        let kind = match &tx.body {
            Body::Transfer { coin, to, amount } => TxKind::Transfer {
                coin: *coin,
                to: *to,
                amount: *amount,
            },
            Body::Call {
                contract, input, ..
            } => TxKind::Call {
                contract: *contract,
                value: Vec::new(),
                input: input.clone(),
            },
            Body::CallWith {
                contract,
                value,
                input,
                ..
            } => TxKind::Call {
                contract: *contract,
                value: value.clone(),
                input: input.clone(),
            },
            Body::Leave => TxKind::Leave,
            Body::Deploy { code, .. } => TxKind::Deploy { bytes: code.len() },
            Body::ProposeRuntime { code } => TxKind::ProposeRuntime {
                bytes: code.len(),
                hash: crate::runtime::runtime_hash(code),
            },
            Body::ApproveRuntime { hash } => TxKind::ApproveRuntime { hash: *hash },
        };
        let rejected = |sender, error: Error| TxReport {
            id: Hash::default(),
            sender,
            kind: kind.clone(),
            outcome: TxOutcome::Rejected {
                reason: error.to_string(),
            },
            fee: 0,
            burned: 0,
            tip: 0,
            calls: Vec::new(),
        };

        let sender = match tx.sender(self.chain_id()) {
            Ok(sender) => sender,
            Err(error) => return rejected(None, error),
        };
        if matches!(
            tx.body,
            Body::ProposeRuntime { .. } | Body::ApproveRuntime { .. }
        ) {
            return self.apply_governance(slot, sender, tx, kind);
        }
        // The node's own rules (a `Leave` needs a seat) come before the
        // runtime sees anything, so a refusal costs nothing and moves no
        // nonce.
        if let Err(error) = self.precheck_rules(sender, &tx.body) {
            return rejected(Some(sender), error);
        }
        // The runtime checks the number and the fee, reserves the fee, runs
        // the transfer (or asks the node to run the call, deploy or leave),
        // and refunds what was not used.
        let body = tx.body.encode();
        // Frames left by an earlier dry run are not this transaction's.
        self.contracts.take_last_calls();
        let price = self.price_of(tx);
        let applied = self.runtime.apply(
            world!(self, slot, Some(sender)),
            tx.nonce,
            proposer,
            price,
            &body,
        );
        let calls = self.contracts.take_last_calls();
        let (applied, effect) = match applied {
            Applied::Ran { applied, effect } => (applied, effect),
            Applied::Crashed {
                reason,
                effect: None,
            } => {
                return rejected(Some(sender), Error::Runtime(reason));
            }
            // The call it made stands; the rest of its work was undone, so
            // the whole reservation stays paid.
            Applied::Crashed {
                effect: Some(outcome),
                ..
            } => {
                // The reservation stands: what the runtime in force charges
                // at most, not the genesis price list (QW-27).
                let fee = self
                    .fee_cap_at(&tx.body, price.max_fee)
                    .unwrap_or_else(|_| fees::cap(&tx.body));
                return TxReport {
                    id: Hash::default(),
                    sender: Some(sender),
                    kind,
                    outcome,
                    fee,
                    burned: 0,
                    tip: 0,
                    calls,
                };
            }
        };
        use qwill_runtime_api::outcome as ran;
        let outcome = match (applied.outcome, effect) {
            // A refusal after the call ran would hide what the call did:
            // report the call, and the fee that stood (QW-27).
            (ran::REJECTED, None) => {
                let error = status_error(applied.status, applied.a, applied.b)
                    .unwrap_or(Error::Runtime("refused without a reason".into()));
                return rejected(Some(sender), error);
            }
            (_, Some(outcome)) => outcome,
            (ran::MOVED, None) => TxOutcome::Moved,
            (_, None) => TxOutcome::Failed {
                reason: status_error(applied.status, applied.a, applied.b)
                    .map_or_else(|| "failed".to_string(), |e| e.to_string()),
                gas_used: applied.gas_used,
            },
        };
        TxReport {
            id: Hash::default(),
            sender: Some(sender),
            kind,
            outcome,
            fee: applied.fee,
            burned: applied.burned,
            tip: applied.tipped,
            calls,
        }
    }

    /// Has the runtime create this slot's reward and share it, and the slot's
    /// fees, by utility points. `seats` is how many seats could vote this slot.
    fn pay(
        &mut self,
        slot: u64,
        seats: usize,
        proposer: Address,
        voters: &BTreeSet<Address>,
        txs_served: u64,
    ) -> Result<Vec<Reward>> {
        let block = qwill_runtime_api::EndBlock {
            slot,
            seats: seats as u32,
            proposer: proposer.0,
            txs_served,
            voters: voters.iter().map(|who| who.0).collect(),
        };
        // A failing runtime pays nothing this block (its writes are undone);
        // the fees wait in the pool for the next one.
        let payouts = match self.runtime.end_block(world!(self, slot, None), &block) {
            Ok(payouts) => payouts,
            Err(_) => return Ok(Vec::new()),
        };
        Ok(payouts
            .0
            .into_iter()
            .map(|paid| Reward {
                who: Address(paid.who),
                points: paid.points,
                amount: paid.amount,
                fees: paid.fees,
            })
            .collect())
    }

    /// Updates everyone's running record after a final slot.
    fn record(
        &mut self,
        proposer: Address,
        voters: &BTreeSet<Address>,
        absent: &[Address],
        txs_served: u64,
        paid: &[Reward],
    ) {
        for reward in paid {
            let entry = self.utility.entry(reward.who).or_default();
            entry.earned += reward.amount;
            entry.earned_fees += reward.fees;
        }
        for voter in voters {
            let entry = self.utility.entry(*voter).or_default();
            entry.votes += 1;
            entry.points += POINTS_VOTE;
        }
        for missing in absent {
            self.utility.entry(*missing).or_default().missed_votes += 1;
        }
        let entry = self.utility.entry(proposer).or_default();
        entry.proposals += 1;
        entry.txs_served += txs_served;
        entry.points += POINTS_PROPOSE + POINTS_PER_TX * txs_served;
    }
}

/// The gas an outcome used, whether it worked or not.
fn gas_of(outcome: &TxOutcome) -> u64 {
    match outcome {
        TxOutcome::Ok { gas_used, .. }
        | TxOutcome::Deployed { gas_used, .. }
        | TxOutcome::Failed { gas_used, .. } => *gas_used,
        _ => 0,
    }
}

/// How many transactions a leader may put in one block.
pub const fn block_capacity() -> usize {
    MAX_TXS_PER_BLOCK
}

/// The gas a transaction asks for, against the block's `BLOCK_GAS_LIMIT`.
pub fn tx_gas(tx: &Tx) -> u64 {
    match tx {
        Tx::Signed(signed) => signed.body.gas_asked(),
        Tx::Announce(_) | Tx::Evidence(_) => 0,
    }
}

/// The gas a block's transactions ask for together.
pub fn block_gas(txs: &[Tx]) -> u64 {
    txs.iter().map(tx_gas).fold(0, u64::saturating_add)
}

/// Sorted key-value leaves of one state section.
type Leaves = Vec<(Vec<u8>, Vec<u8>)>;

/// What a key holds in the chain's state, and the hashes that tie it to the
/// state root (`Chain::prove`, `verify_state_proof`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateProof {
    pub section: String,
    pub section_root: Hash,
    /// That `section_root` is the section's entry in the state root.
    pub section_proof: crate::merkle::Proof,
    pub key: Vec<u8>,
    /// What the key holds in the section (`None`: nothing).
    pub value: Option<Vec<u8>>,
    pub proof: crate::merkle::Proof,
    /// For a contract: what a key in its storage holds.
    pub storage: Option<StorageProof>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageProof {
    /// The contract's code hash and storage root: its `contracts` value is
    /// `node_hash(code, root)`.
    pub code: Hash,
    pub root: Hash,
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
    pub proof: crate::merkle::Proof,
}

impl StateProof {
    /// The proof as bytes, for the wire (`decode` reads it back).
    pub fn encode(&self) -> Vec<u8> {
        use crate::merkle::Out;
        let mut out = Out::default();
        out.bytes(self.section.as_bytes()).bytes(&self.section_root);
        self.section_proof.write(&mut out);
        out.bytes(&self.key).opt(self.value.as_deref());
        self.proof.write(&mut out);
        match &self.storage {
            Some(s) => {
                out.0.push(1);
                out.bytes(&s.code)
                    .bytes(&s.root)
                    .bytes(&s.key)
                    .opt(s.value.as_deref());
                s.proof.write(&mut out);
            }
            None => out.0.push(0),
        }
        out.0
    }

    /// Reads `encode`'s bytes; `None` for anything else.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        use crate::merkle::{In, Proof};
        let mut input = In(bytes);
        let section = String::from_utf8(input.bytes()?).ok()?;
        let section_root: Hash = input.bytes()?.try_into().ok()?;
        let section_proof = Proof::read(&mut input)?;
        let key = input.bytes()?;
        let value = input.opt()?;
        let proof = Proof::read(&mut input)?;
        let storage = match *input.bytes_raw(1)?.first()? {
            0 => None,
            1 => Some(StorageProof {
                code: input.bytes()?.try_into().ok()?,
                root: input.bytes()?.try_into().ok()?,
                key: input.bytes()?,
                value: input.opt()?,
                proof: Proof::read(&mut input)?,
            }),
            _ => return None,
        };
        input.done().then_some(Self {
            section,
            section_root,
            section_proof,
            key,
            value,
            proof,
            storage,
        })
    }
}

/// Checks a `StateProof` against a state root (from a block you trust):
/// that the section, the key's value, and (for storage) the stored value
/// all hang from `state_root`. Needs no chain, only the proof.
pub fn verify_state_proof(state_root: &Hash, proof: &StateProof) -> bool {
    use crate::merkle::{node_hash, verify};
    let section_ok = verify(
        state_root,
        proof.section.as_bytes(),
        Some(&proof.section_root),
        &proof.section_proof,
    );
    let key_ok = verify(
        &proof.section_root,
        &proof.key,
        proof.value.as_deref(),
        &proof.proof,
    );
    let storage_ok = match &proof.storage {
        None => true,
        Some(s) => {
            proof.section == "contracts"
                && proof.value.as_deref() == Some(&node_hash(&s.code, &s.root)[..])
                && verify(&s.root, &s.key, s.value.as_deref(), &s.proof)
        }
    };
    section_ok && key_ok && storage_ok
}
