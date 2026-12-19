//! Consensus for nodes on separate machines: what a node does with each
//! message and each tick of the slot clock. No sockets here, so a whole
//! network can be played in one test (`tests/engine.rs`).
//!
//! ```text
//!   slot s starts (wall clock)
//!     leader of s:   build a block on the head → Proposal
//!     validators:    check it (place, state root, time) → Vote
//!     everyone:      a quorum of votes for a block → final (skipping any
//!                    slots since the head that nothing filled)
//!   behind a peer:   GetBlocks → Blocks (each with its votes) → final
//! ```
//!
//! Dev notes:
//! - **One vote per slot, one round.** A vote key signs once per slot, so a
//!   slot is one proposal and one round of votes. A slot without a quorum
//!   gets no block, and the next block shows it was skipped
//!   (`Chain::finalize_after_gap`), so every node skips the same slots.
//! - **The lock.** A validator that voted for a block not final yet votes
//!   for nothing that skips it for `LOCK_SLOTS` slots. A final block has
//!   votes from more than two thirds of the seats, so a block skipping it
//!   would need some of the same voters: the lock keeps them from it while
//!   the final block's votes spread. This is safe as long as votes reach
//!   every node within `LOCK_SLOTS` slots (a known bound on delay, as any
//!   one-round protocol needs). Lifting that assumption takes several rounds
//!   per slot, which needs vote keys that can sign more than once a slot.
//! - **Who proposes:** `Chain::leader`, the same rotation the devnet uses. A
//!   silent leader costs one slot.
//! - **What is trusted:** nothing a peer says. Proposals are checked as a
//!   validator would before voting; votes and blocks from `Blocks` are
//!   checked by `Chain::finalize`, signatures and quorum included.
//! - The engine keeps every final block with its votes (`certified`), to
//!   answer `GetBlocks`; the node writes them to disk.

use crate::message::{Certified, Message, MAX_BLOCKS_PER_ANSWER};
use qwill_chain::{
    Action, Block, Chain, Finalized, Hash, Tx, TxKind, TxOutcome, Validator, Vote,
    MAX_TXS_PER_BLOCK,
};
use qwill_contracts::Address;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Slots a validator stays locked on a block it voted for (see the notes).
pub const LOCK_SLOTS: u64 = 4;
/// Most transactions waiting in the pool.
pub const MAX_POOL: usize = 10_000;
/// Ticks between `Status` messages.
const STATUS_EVERY: u64 = 4;

/// What the engine wants sent.
#[derive(Debug, Default)]
pub struct Output {
    /// To every peer.
    pub broadcast: Vec<Message>,
    /// To the peer whose message this answers.
    pub reply: Vec<Message>,
    /// Blocks that became final here, in order, with the votes that made
    /// them final (the node stores these).
    pub finalized: Vec<(Certified, Finalized)>,
}

pub struct Engine {
    pub chain: Chain,
    validator: Option<Validator>,
    start_ms: u64,
    slot_ms: u64,
    listen: String,
    pool: Vec<Tx>,
    pool_ids: HashSet<Hash>,
    /// The leader's first proposal for each slot not final yet.
    proposals: BTreeMap<u64, Block>,
    /// Votes by block id.
    votes: BTreeMap<Hash, BTreeMap<Address, Vote>>,
    /// Slot and block of this validator's last vote.
    locked: Option<(u64, Hash)>,
    /// Slots this node proposed in.
    proposed: BTreeSet<u64>,
    certified: Vec<Certified>,
    seen: HashSet<Hash>,
    ticks: u64,
}

impl Engine {
    /// An engine for `chain`, whose slot 0 began at `start_ms` and whose
    /// slots last `slot_ms`. With `validator`, it proposes and votes.
    pub fn new(
        chain: Chain,
        validator: Option<Validator>,
        start_ms: u64,
        slot_ms: u64,
        listen: String,
    ) -> Self {
        Self {
            chain,
            validator,
            start_ms,
            slot_ms: slot_ms.max(1),
            listen,
            pool: Vec::new(),
            pool_ids: HashSet::new(),
            proposals: BTreeMap::new(),
            votes: BTreeMap::new(),
            locked: None,
            proposed: BTreeSet::new(),
            certified: Vec::new(),
            seen: HashSet::new(),
            ticks: 0,
        }
    }

    /// The slot the wall clock is in.
    pub fn wall_slot(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.start_ms) / self.slot_ms
    }

    /// How long a slot lasts.
    pub fn slot_ms(&self) -> u64 {
        self.slot_ms
    }

    pub fn validator(&self) -> Option<&Validator> {
        self.validator.as_ref()
    }

    /// Final blocks this engine holds, oldest first.
    pub fn certified(&self) -> &[Certified] {
        &self.certified
    }

    /// Takes a final block read back from disk (already checked once, and
    /// checked again here).
    pub fn restore(&mut self, block: Certified) -> qwill_chain::Result<Finalized> {
        let (_, done) = self.chain.finalize_after_gap(&block.block, &block.votes)?;
        self.certified.push(block);
        Ok(done)
    }

    /// Our status, for a new peer.
    pub fn status(&self) -> Message {
        Message::Status {
            next_slot: self.chain.next_slot(),
            head: self.chain.head(),
            listen: self.listen.clone(),
        }
    }

    /// The slot clock moved (call often: several times a slot).
    pub fn tick(&mut self, now_ms: u64) -> Output {
        let mut out = Output::default();
        self.ticks += 1;
        if self.ticks.is_multiple_of(STATUS_EVERY) {
            out.broadcast.push(self.status());
        }
        let slot = self.wall_slot(now_ms);
        let chain_id = self.chain.chain_id();
        if let Some(v) = &mut self.validator {
            if let Ok((_, actions)) = v.maintain(slot, chain_id) {
                for Action::Announce(bytes) in actions {
                    let tx = Tx::Announce(bytes);
                    self.add_to_pool(tx.clone());
                    out.broadcast.push(Message::Tx(tx));
                }
            }
        }
        self.propose(slot, now_ms, &mut out);
        out
    }

    fn propose(&mut self, slot: u64, now_ms: u64, out: &mut Output) {
        let Some(me) = self.validator.as_ref().map(|v| v.address) else {
            return;
        };
        if slot < self.chain.next_slot()
            || self.proposed.contains(&slot)
            || self.chain.leader(slot) != Some(me)
            || !self.lock_allows(slot)
        {
            return;
        }
        if !self
            .validator
            .as_ref()
            .is_some_and(|v| v.will_propose(slot))
        {
            return;
        }
        self.proposed.insert(slot);
        let mut nonces = BTreeMap::new();
        let mut txs = Vec::new();
        let mut gas = 0u64;
        for tx in &self.pool {
            if txs.len() >= MAX_TXS_PER_BLOCK {
                break;
            }
            let asks = qwill_chain::tx_gas(tx);
            if gas + asks > qwill_chain::BLOCK_GAS_LIMIT {
                continue;
            }
            if self.chain.admit(slot, tx, &mut nonces).is_ok() {
                gas += asks;
                txs.push(tx.clone());
            }
        }
        let block = Block {
            slot,
            parent: self.chain.head(),
            proposer: me,
            time_ms: now_ms.max(self.chain.head_time_ms() + 1),
            state_root: self.chain.state_root_for(slot),
            last_commit: self.chain.head_votes().to_vec(),
            txs,
        };
        out.broadcast.push(Message::Proposal(block.clone()));
        self.on_proposal(block, now_ms, out);
    }

    /// Whether this validator may vote for (or propose) a block at `slot`
    /// on the current head (see the lock in the notes).
    fn lock_allows(&self, slot: u64) -> bool {
        match self.locked {
            Some((voted, block)) if voted >= self.chain.next_slot() => {
                // Voted for something not final yet: only a block built on
                // it would be safe, and blocks are only built on final ones.
                block == self.chain.head() || slot >= voted + LOCK_SLOTS
            }
            _ => true,
        }
    }

    /// A message from a peer.
    pub fn handle(&mut self, message: Message, now_ms: u64) -> Output {
        let mut out = Output::default();
        match message {
            Message::Status { next_slot, .. } => {
                if next_slot > self.chain.next_slot() {
                    out.reply.push(Message::GetBlocks {
                        from: self.chain.next_slot(),
                        max: MAX_BLOCKS_PER_ANSWER,
                    });
                }
            }
            Message::Tx(tx) => {
                if self.add_to_pool(tx.clone()) {
                    out.broadcast.push(Message::Tx(tx));
                }
            }
            Message::Proposal(block) => {
                if self.seen.insert(block.hash())
                    && self.on_proposal(block.clone(), now_ms, &mut out)
                {
                    out.broadcast.push(Message::Proposal(block));
                }
            }
            Message::Vote(vote) => {
                let key = qwill_chain::shake::<32>("qwill/net/seen-vote/v1", &[&vote.encode()]);
                if self.seen.insert(key) && self.on_vote(vote.clone(), &mut out) {
                    out.broadcast.push(Message::Vote(vote));
                }
            }
            Message::GetBlocks { from, max } => {
                let start = self.certified.partition_point(|c| c.block.slot < from);
                let list: Vec<Certified> = self.certified[start..]
                    .iter()
                    .take(max.min(MAX_BLOCKS_PER_ANSWER) as usize)
                    .cloned()
                    .collect();
                if !list.is_empty() {
                    out.reply.push(Message::Blocks(list));
                }
            }
            Message::Blocks(list) => {
                let full = list.len() as u32 >= MAX_BLOCKS_PER_ANSWER;
                for certified in list {
                    if certified.block.slot < self.chain.next_slot() {
                        continue;
                    }
                    if self.finalize(certified, &mut out).is_err() {
                        break;
                    }
                }
                if full {
                    out.reply.push(Message::GetBlocks {
                        from: self.chain.next_slot(),
                        max: MAX_BLOCKS_PER_ANSWER,
                    });
                }
            }
            // Peer exchange and pings are the node's business.
            Message::GetPeers | Message::Peers(_) | Message::Ping(_) | Message::Pong(_) => {}
        }
        out
    }

    /// Keeps a proposal (and votes for it, as a validator, if it checks
    /// out). Returns whether it is worth passing on.
    fn on_proposal(&mut self, block: Block, now_ms: u64, out: &mut Output) -> bool {
        let slot = block.slot;
        if slot < self.chain.next_slot()
            || slot > self.wall_slot(now_ms) + 1
            || self.chain.leader(slot) != Some(block.proposer)
            || self.proposals.contains_key(&slot)
        {
            return false;
        }
        if self.chain.check_proposal(&block).is_err() {
            return false;
        }
        self.proposals.insert(slot, block.clone());
        let id = block.hash();
        let voting = self
            .validator
            .as_ref()
            .is_some_and(|v| self.chain.validators(slot).contains(&v.address));
        if voting
            && slot == self.wall_slot(now_ms)
            && self.lock_allows(slot)
            && self.chain.check_block_time(&block, now_ms).is_ok()
        {
            if let Some(vote) = self.validator.as_mut().and_then(|v| v.vote(slot, &id)) {
                self.locked = Some((slot, id));
                out.broadcast.push(Message::Vote(vote.clone()));
                self.on_vote(vote, out);
            }
        }
        // Votes may have come before the block.
        self.try_finalize(id, out);
        true
    }

    /// Keeps a vote, and finalizes its block if that made a quorum. Returns
    /// whether it is worth passing on.
    fn on_vote(&mut self, vote: Vote, out: &mut Output) -> bool {
        if vote.slot < self.chain.next_slot()
            || !self.chain.validators(vote.slot).contains(&vote.voter)
        {
            return false;
        }
        let block = vote.block;
        let entry = self.votes.entry(block).or_default();
        if entry.contains_key(&vote.voter) {
            return false;
        }
        entry.insert(vote.voter, vote);
        self.try_finalize(block, out);
        true
    }

    fn try_finalize(&mut self, id: Hash, out: &mut Output) {
        let Some(votes) = self.votes.get(&id) else {
            return;
        };
        let Some(block) = self.proposals.values().find(|b| b.hash() == id).cloned() else {
            return;
        };
        let need = Chain::quorum(self.chain.validators(block.slot).len());
        if votes.len() < need {
            return;
        }
        let votes: Vec<Vote> = votes.values().cloned().collect();
        let _ = self.finalize(Certified { block, votes }, out);
    }

    fn finalize(&mut self, certified: Certified, out: &mut Output) -> qwill_chain::Result<()> {
        let (_, done) = self
            .chain
            .finalize_after_gap(&certified.block, &certified.votes)?;
        // Keep only the votes that counted, so a stored block proves itself.
        let counted: BTreeSet<Address> = done.voters.iter().copied().collect();
        let certified = Certified {
            votes: certified
                .votes
                .into_iter()
                .filter(|v| counted.contains(&v.voter))
                .collect(),
            block: certified.block,
        };
        let slot = certified.block.slot;
        let included: HashSet<Hash> = certified.block.txs.iter().map(Tx::id).collect();
        self.pool.retain(|tx| !included.contains(&tx.id()));
        self.pool_ids.retain(|id| !included.contains(id));
        self.proposals.retain(|s, _| *s > slot);
        let live: HashSet<Hash> = self.proposals.values().map(Block::hash).collect();
        self.votes
            .retain(|id, votes| live.contains(id) || votes.values().any(|v| v.slot > slot));
        self.proposed.retain(|s| *s > slot);
        if self.seen.len() > 100_000 {
            self.seen.clear();
        }
        self.note_announcements(&done);
        self.certified.push(certified.clone());
        out.finalized.push((certified, done));
        Ok(())
    }

    /// Tells our validator whether the chain took its key announcements.
    fn note_announcements(&mut self, done: &Finalized) {
        let Some(v) = &mut self.validator else {
            return;
        };
        for tx in &done.txs {
            if tx.kind != TxKind::Announce || tx.sender != Some(v.address) {
                continue;
            }
            match tx.outcome {
                TxOutcome::Announced { .. } => v.announcement_registered(),
                TxOutcome::Rejected { .. } => v.announcement_failed(),
                _ => {}
            }
        }
    }

    /// Adds a transaction the chain would take. Returns whether it is new.
    pub fn add_to_pool(&mut self, tx: Tx) -> bool {
        let id = tx.id();
        if self.pool.len() >= MAX_POOL || self.pool_ids.contains(&id) {
            return false;
        }
        let mut nonces = BTreeMap::new();
        // Senders with transactions waiting: count those numbers as used.
        if let Tx::Signed(signed) = &tx {
            if let Ok(sender) = signed.sender(self.chain.chain_id()) {
                let waiting = self
                    .pool
                    .iter()
                    .filter(|t| match t {
                        Tx::Signed(s) => s.sender(self.chain.chain_id()).ok() == Some(sender),
                        _ => false,
                    })
                    .count() as u64;
                nonces.insert(sender, self.chain.ledger.nonce(sender) + waiting);
            }
        }
        if self
            .chain
            .admit(self.chain.next_slot(), &tx, &mut nonces)
            .is_err()
        {
            return false;
        }
        self.pool_ids.insert(id);
        self.pool.push(tx);
        true
    }

    /// Transactions waiting, oldest first.
    pub fn pool(&self) -> &[Tx] {
        &self.pool
    }
}
