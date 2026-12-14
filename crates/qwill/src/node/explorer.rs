//! The explorer: a searchable record of every block, transaction and account,
//! plus the stats shown at the top of the front end.
//!
//! ```text
//!     GET /api/explorer/blocks   ?before=SLOT&limit=N        recent blocks, newest first
//!     GET /api/explorer/block    ?slot=N or ?hash=0x…        one block with its transactions
//!     GET /api/explorer/txs      ?before=SEQ&limit=N&address=0x…   recent transactions
//!     GET /api/explorer/tx       ?id=0x…                     one transaction
//!     GET /api/explorer/address  ?address=0x… or a name      balances, seat, history
//!     GET /api/explorer/holders  ?limit=N                    the biggest balances
//!     GET /api/explorer/search   ?q=…                        what a search box means
//! ```
//!
//! Dev notes:
//! - **What this is.** The chain itself keeps only what it needs to run (balances,
//!   seats, the head). Everything shown here is recorded by the node as slots
//!   land (`Explorer::record`), so the explorer knows only what happened since
//!   this node started. It is **in memory and not saved**: restart the node and
//!   it starts over. Real persistence is a later job (the chain has none yet).
//! - **It is bounded.** At most `BLOCK_CAP` blocks and `TX_CAP` transactions are
//!   kept; the oldest go first. A lookup of something older says it is not
//!   recorded rather than guessing.
//! - **Time is the node's own clock.** The chain has no clock (nodes would not
//!   agree), so "seen" times and the block-speed stats are what *this node*
//!   observed. They say how fast this devnet is running, nothing about the
//!   chain's rules. The chain's own time is the slot (`SLOT_SECONDS` apiece).
//! - **No floating point.** Rates are whole numbers: `…_permille` is parts per
//!   thousand, `…_x100` is hundredths, so 1,250 permille is 125.0% and 2,350 in
//!   `…_x100` is 23.50. The page does the formatting.
//! - The stats are part of `/api/state` (`"stats"`), so every page can use them.
//!   The lists are fetched on demand, because they are bigger.

use super::actions::{parse_address, Reply};
use super::http::Request;
use super::json::{array, Obj};
use super::state::Node;
use qwill_chain::{
    epoch_of, spaces_address, Chain, Coin, Finalized, Hash, Reward, SlotReport, SlotResult, TxKind,
    TxOutcome, TxReport, FEE_POOL, MAX_TXS_PER_BLOCK, SLOT_SECONDS,
};
use qwill_contracts::Address;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

// ── Settings ────────────────────────────────────────────────────────────
/// Most blocks kept.
const BLOCK_CAP: usize = 5_000;
/// Most transactions kept.
const TX_CAP: usize = 20_000;
/// Slots the speed and fill stats look back over.
const WINDOW: usize = 60;
/// Page sizes for the lists.
const PAGE_DEFAULT: usize = 20;
const PAGE_MAX: usize = 100;
/// Most transactions shown on an address page.
const ADDRESS_TXS: usize = 50;
/// An address's list of transaction numbers is trimmed to this many.
const ADDRESS_KEEP: usize = 2_000;

// ── What is recorded ────────────────────────────────────────────────────
struct BlockRec {
    slot: u64,
    hash: Hash,
    parent: Hash,
    proposer: Address,
    /// Validators that could vote this slot, and votes needed.
    validators: usize,
    quorum: usize,
    voters: Vec<Address>,
    absent: Vec<Address>,
    bad_votes: usize,
    /// The block's transactions are the ones numbered `first_seq` onward.
    first_seq: u64,
    tx_count: usize,
    gas: u64,
    fees: u128,
    rewards: Vec<Reward>,
    released: Vec<(Address, u128)>,
    seen_ms: u64,
}

struct TxRec {
    seq: u64,
    slot: u64,
    index: usize,
    report: TxReport,
    seen_ms: u64,
}

/// What the stats need to know about one played slot.
struct Sample {
    slot: u64,
    seen_ms: u64,
    finalized: bool,
    txs: usize,
    gas: u64,
    voters: usize,
    validators: usize,
}

#[derive(Default)]
pub struct Explorer {
    blocks: VecDeque<BlockRec>,
    txs: BTreeMap<u64, TxRec>,
    by_id: HashMap<Hash, u64>,
    by_address: HashMap<Address, Vec<u64>>,
    next_seq: u64,
    window: VecDeque<Sample>,
    txs_total: u64,
    txs_ok: u64,
    txs_failed: u64,
    fees_total: u128,
    gas_total: u128,
}

impl Explorer {
    /// Records one played slot. `seen_ms` is the node's clock, milliseconds
    /// since 1970.
    pub fn record(&mut self, report: &SlotReport, seen_ms: u64) {
        let (finalized, txs, gas, voters) = match &report.result {
            SlotResult::Finalized(done) => (true, done.txs.len(), done.gas_used, done.voters.len()),
            SlotResult::Skipped { .. } => (false, 0, 0, 0),
        };
        if self.window.len() == WINDOW {
            self.window.pop_front();
        }
        self.window.push_back(Sample {
            slot: report.slot,
            seen_ms,
            finalized,
            txs,
            gas,
            voters,
            validators: report.validators,
        });
        if let SlotResult::Finalized(done) = &report.result {
            self.record_block(report, done, seen_ms);
        }
    }

    fn record_block(&mut self, report: &SlotReport, done: &Finalized, seen_ms: u64) {
        let first_seq = self.next_seq;
        for (index, tx) in done.txs.iter().enumerate() {
            let seq = self.next_seq;
            self.next_seq += 1;
            self.by_id.insert(tx.id, seq);
            for who in involved(tx) {
                let list = self.by_address.entry(who).or_default();
                if list.last() != Some(&seq) {
                    list.push(seq);
                }
                if list.len() > ADDRESS_KEEP * 2 {
                    list.drain(..ADDRESS_KEEP);
                }
            }
            self.txs_total += 1;
            match tx.outcome {
                TxOutcome::Failed { .. } | TxOutcome::Rejected { .. } => self.txs_failed += 1,
                _ => self.txs_ok += 1,
            }
            self.txs.insert(
                seq,
                TxRec {
                    seq,
                    slot: report.slot,
                    index,
                    report: tx.clone(),
                    seen_ms,
                },
            );
        }
        while self.txs.len() > TX_CAP {
            if let Some((_, old)) = self.txs.pop_first() {
                self.by_id.remove(&old.report.id);
            }
        }
        self.fees_total += done.fees;
        self.gas_total += u128::from(done.gas_used);
        self.blocks.push_back(BlockRec {
            slot: report.slot,
            hash: done.block,
            parent: done.parent,
            proposer: done.proposer,
            validators: report.validators,
            quorum: done.quorum,
            voters: done.voters.clone(),
            absent: done.absent.clone(),
            bad_votes: done.bad_votes,
            first_seq,
            tx_count: done.txs.len(),
            gas: done.gas_used,
            fees: done.fees,
            rewards: done.rewards.clone(),
            released: done.released.iter().map(|r| (r.who, r.amount)).collect(),
            seen_ms,
        });
        if self.blocks.len() > BLOCK_CAP {
            self.blocks.pop_front();
        }
    }

    fn block_at(&self, slot: u64) -> Option<&BlockRec> {
        self.blocks
            .binary_search_by_key(&slot, |b| b.slot)
            .ok()
            .map(|i| &self.blocks[i])
    }

    fn block_by_hash(&self, hash: &Hash) -> Option<&BlockRec> {
        self.blocks.iter().rev().find(|b| &b.hash == hash)
    }

    fn tx_by_id(&self, id: &Hash) -> Option<&TxRec> {
        self.by_id.get(id).and_then(|seq| self.txs.get(seq))
    }
}

/// Every account a transaction is about: who sent it and who it touched.
fn involved(tx: &TxReport) -> Vec<Address> {
    let mut who: Vec<Address> = tx.sender.into_iter().collect();
    match (&tx.kind, &tx.outcome) {
        (TxKind::Transfer { to, .. }, _) => who.push(*to),
        (TxKind::Call { contract, .. }, outcome) => {
            who.push(*contract);
            // Contracts it called along the way count too.
            if let TxOutcome::Ok { emitters, .. } = outcome {
                for emitter in emitters {
                    if !who.contains(emitter) {
                        who.push(*emitter);
                    }
                }
            }
        }
        (_, TxOutcome::Deployed { contract, .. }) => who.push(*contract),
        _ => {}
    }
    who
}

/// The node's clock in milliseconds since 1970.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

// ── Small helpers ───────────────────────────────────────────────────────
fn hex(hash: &[u8]) -> String {
    let mut out = String::with_capacity(2 + hash.len() * 2);
    out.push_str("0x");
    for byte in hash {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn parse_hash(text: &str) -> Option<Hash> {
    let text = text.trim();
    let text = text.strip_prefix("0x").unwrap_or(text);
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn limit(request: &Request) -> usize {
    request
        .param("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(PAGE_DEFAULT, |n| n.clamp(1, PAGE_MAX))
}

fn median(mut values: Vec<u64>) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    values[values.len() / 2]
}

fn permille(part: u64, whole: u64) -> u64 {
    part.saturating_mul(1000).checked_div(whole).unwrap_or(0)
}

fn status(outcome: &TxOutcome) -> &'static str {
    match outcome {
        TxOutcome::Failed { .. } => "failed",
        TxOutcome::Rejected { .. } => "rejected",
        _ => "ok",
    }
}

fn kind_name(kind: &TxKind) -> &'static str {
    match kind {
        TxKind::Transfer { .. } => "transfer",
        TxKind::Call { .. } => "call",
        TxKind::Announce => "announcement",
        TxKind::Leave => "leave",
        TxKind::Deploy { .. } => "deploy",
        TxKind::ProposeRuntime { .. } => "propose_runtime",
        TxKind::ApproveRuntime { .. } => "approve_runtime",
    }
}

// ── Everything below reads the node ─────────────────────────────────────
impl Node {
    /// `GET /api/logs?contract=&topic=&before=&limit=`: contracts' `Log` events,
    /// newest first, from the transactions the explorer still remembers.
    /// `topic` matches a log's first topic (by convention, which event it
    /// is); `before` is a `seq` from an earlier page.
    pub(super) fn explorer_logs(&self, request: &Request) -> Reply {
        let contract = match request.param("contract") {
            Some(text) if !text.is_empty() => Some(super::actions::account(self, text)?),
            _ => None,
        };
        let topic: Option<[u8; 32]> = match request.param("topic") {
            Some(text) if !text.is_empty() => Some(
                crate::hex::decode(text.trim_start_matches("0x"))
                    .ok()
                    .and_then(|b| b.try_into().ok())
                    .ok_or("a topic is 32 bytes of hex")?,
            ),
            _ => None,
        };
        let before: u64 = request
            .param("before")
            .and_then(|b| b.parse().ok())
            .unwrap_or(u64::MAX);
        let limit: usize = request
            .param("limit")
            .and_then(|l| l.parse().ok())
            .unwrap_or(50)
            .clamp(1, 200);
        let mut found = Vec::new();
        let mut last_seq = None;
        'txs: for (seq, rec) in self.explorer.txs.range(..before).rev() {
            let (events, emitters) = match &rec.report.outcome {
                TxOutcome::Ok {
                    events, emitters, ..
                }
                | TxOutcome::Deployed {
                    events, emitters, ..
                } => (events, emitters),
                _ => continue,
            };
            for (index, (event, emitter)) in events.iter().zip(emitters).enumerate() {
                let qwill_contracts::Event::Log { topics, data } = event else {
                    continue;
                };
                if contract.is_some_and(|s| s != *emitter)
                    || topic.is_some_and(|t| topics.first() != Some(&t))
                {
                    continue;
                }
                found.push(
                    Obj::new()
                        .num("seq", *seq)
                        .num("slot", rec.slot)
                        .str("tx", &hex(&rec.report.id))
                        .num("index", index as u64)
                        .raw("contract", &self.party(*emitter))
                        .raw(
                            "topics",
                            &array(topics.iter().map(|t| format!("\"{}\"", hex(t)))),
                        )
                        .str("data", &crate::hex::encode(data))
                        .finish(),
                );
                last_seq = Some(*seq);
                if found.len() >= limit {
                    break 'txs;
                }
            }
        }
        let mut out = Obj::new().flag("ok", true).raw("logs", &array(found));
        if let Some(seq) = last_seq {
            out = out.num("next_before", seq);
        }
        Ok(out.finish())
    }

    /// `{"address":"0x…","name":"alice"}`; the name is left out when nobody
    /// has told the node one.
    pub(super) fn party(&self, address: Address) -> String {
        let named = Obj::new().str("address", &address.to_string());
        let named = if address == FEE_POOL {
            named.str("name", "fee pool")
        } else if address == spaces_address() {
            named.str("name", "spaces")
        } else if address == qwill_chain::streams_address() {
            named.str("name", "streams")
        } else if address == qwill_chain::media_address() {
            named.str("name", "media")
        } else if address.is_zero() {
            named.str("name", "nobody")
        } else if let Some(name) = self.name_of(address) {
            named.str("name", &name)
        } else {
            named
        };
        // The name the account took on the chain, which the pages show as @handle.
        match super::streams::chain_name(self, address) {
            Some(handle) => named.str("handle", &handle).finish(),
            None => named.finish(),
        }
    }

    fn tx_json(&self, rec: &TxRec) -> String {
        let report = &rec.report;
        let mut out = Obj::new()
            .str("id", &hex(&report.id))
            .num("seq", rec.seq)
            .num("slot", rec.slot)
            .num("index", rec.index as u64)
            .num("seen_ms", rec.seen_ms)
            .str("kind", kind_name(&report.kind))
            .str("status", status(&report.outcome))
            .big("fee", report.fee);
        out = match report.sender {
            Some(sender) => out.raw("from", &self.party(sender)),
            None => out.raw("from", "null"),
        };
        out = match &report.kind {
            TxKind::Transfer { coin, to, amount } => out
                .str("coin", coin.symbol())
                .raw("to", &self.party(*to))
                .big("amount", *amount),
            TxKind::Call {
                contract,
                value,
                input,
            } => {
                let coins: Vec<String> = value
                    .iter()
                    .map(|(coin, amount)| {
                        Obj::new()
                            .str("coin", coin.symbol())
                            .big("amount", *amount)
                            .finish()
                    })
                    .collect();
                out.raw("to", &self.party(*contract))
                    .raw("value", &array(coins))
                    .str("input", &hex(input))
            }
            TxKind::Deploy { bytes } => out.num("bytes", *bytes as u64),
            TxKind::ProposeRuntime { bytes, hash } => {
                out.num("bytes", *bytes as u64).str("runtime", &hex(hash))
            }
            TxKind::ApproveRuntime { hash } => out.str("runtime", &hex(hash)),
            TxKind::Announce | TxKind::Leave => out,
        };
        match &report.outcome {
            TxOutcome::Ok {
                gas_used,
                events,
                emitters,
            } => out
                .num("gas", *gas_used)
                .num("events", events.len() as u64)
                .raw("contracts", &self.contracts_json(emitters)),
            TxOutcome::Deployed {
                contract,
                gas_used,
                events,
                ..
            } => out
                .num("gas", *gas_used)
                .num("events", events.len() as u64)
                .raw("contract", &self.party(*contract)),
            TxOutcome::Announced { first_slot, joined } => {
                out.num("first_slot", *first_slot).flag("joined", *joined)
            }
            TxOutcome::Leaving { leaves_at } => out.num("leaves_at", *leaves_at),
            TxOutcome::Failed { reason, gas_used } => {
                out.num("gas", *gas_used).str("reason", reason)
            }
            TxOutcome::Rejected { reason } => out.str("reason", reason),
            TxOutcome::Moved => out,
            TxOutcome::Proposed {
                version,
                approvals,
                needed,
                activates_at,
                ..
            } => {
                let out = out
                    .num("version", u64::from(*version))
                    .num("approvals", *approvals as u64)
                    .num("needed", *needed as u64);
                match activates_at {
                    Some(at) => out.num("activates_at", *at),
                    None => out.raw("activates_at", "null"),
                }
            }
            TxOutcome::Approved {
                approvals,
                needed,
                activates_at,
                ..
            } => {
                let out = out
                    .num("approvals", *approvals as u64)
                    .num("needed", *needed as u64);
                match activates_at {
                    Some(at) => out.num("activates_at", *at),
                    None => out.raw("activates_at", "null"),
                }
            }
        }
        .finish()
    }

    /// A transaction's `Log` events, in order, each with the contract that
    /// emitted it, for a page to decode with that contract's ABI.
    fn logs_json(&self, outcome: &TxOutcome) -> String {
        let (events, emitters) = match outcome {
            TxOutcome::Ok {
                events, emitters, ..
            }
            | TxOutcome::Deployed {
                events, emitters, ..
            } => (events, emitters),
            _ => return "[]".to_string(),
        };
        array(
            events
                .iter()
                .zip(emitters)
                .enumerate()
                .filter_map(|(index, (event, emitter))| {
                    let qwill_contracts::Event::Log { topics, data } = event else {
                        return None;
                    };
                    Some(
                        Obj::new()
                            .num("index", index as u64)
                            .raw("contract", &self.party(*emitter))
                            .raw(
                                "topics",
                                &array(topics.iter().map(|t| format!("\"{}\"", hex(t)))),
                            )
                            .str("data", &hex(data))
                            .finish(),
                    )
                }),
        )
    }

    /// The contracts that emitted events in a transaction, each once, in order.
    fn contracts_json(&self, emitters: &[Address]) -> String {
        let mut seen: Vec<Address> = Vec::new();
        for emitter in emitters {
            if !seen.contains(emitter) {
                seen.push(*emitter);
            }
        }
        array(seen.into_iter().map(|a| self.party(a)))
    }

    fn block_json(&self, rec: &BlockRec, full: bool) -> String {
        let mut out = Obj::new()
            .num("slot", rec.slot)
            .str("hash", &hex(&rec.hash))
            .str("parent", &hex(&rec.parent))
            .raw("proposer", &self.party(rec.proposer))
            .num("seen_ms", rec.seen_ms)
            .num("txs", rec.tx_count as u64)
            .num("gas", rec.gas)
            .big("fees", rec.fees)
            .num("voters", rec.voters.len() as u64)
            .num("validators", rec.validators as u64)
            .num("quorum", rec.quorum as u64)
            .num("absent", rec.absent.len() as u64)
            .num("bad_votes", rec.bad_votes as u64)
            .num("epoch", epoch_of(rec.slot));
        if full {
            let explorer = &self.explorer;
            let txs = (rec.first_seq..rec.first_seq + rec.tx_count as u64)
                .filter_map(|seq| explorer.txs.get(&seq))
                .map(|tx| self.tx_json(tx));
            out = out
                .raw("txs_list", &array(txs))
                .raw(
                    "voters_list",
                    &array(rec.voters.iter().map(|a| self.party(*a))),
                )
                .raw(
                    "absent_list",
                    &array(rec.absent.iter().map(|a| self.party(*a))),
                )
                .raw(
                    "rewards",
                    &array(rec.rewards.iter().map(|r| {
                        Obj::new()
                            .raw("who", &self.party(r.who))
                            .num("points", r.points)
                            .big("amount", r.amount)
                            .big("fees", r.fees)
                            .finish()
                    })),
                )
                .raw(
                    "released",
                    &array(rec.released.iter().map(|(who, amount)| {
                        Obj::new()
                            .raw("who", &self.party(*who))
                            .big("amount", *amount)
                            .finish()
                    })),
                );
            out = match explorer.block_at(rec.slot.wrapping_sub(1)) {
                Some(prev) if rec.slot > 0 => out.num("prev_slot", prev.slot),
                _ => out,
            };
            // The next recorded block, if any.
            let next = explorer
                .blocks
                .iter()
                .find(|b| b.slot > rec.slot)
                .map(|b| b.slot);
            out = match next {
                Some(slot) => out.num("next_slot", slot),
                None => out,
            };
        }
        out.finish()
    }

    // ── Stats ───────────────────────────────────────────────────────────
    /// The numbers across the top of the front end, as JSON.
    pub fn stats_json(&self) -> String {
        let chain = self.net.chain();
        let now = chain.next_slot();
        let explorer = &self.explorer;
        let samples = &explorer.window;
        let n = samples.len() as u64;

        // Median gap between consecutive slots on this node's clock. A median
        // shrugs off a pause in the middle of the window.
        let gaps: Vec<u64> = samples
            .iter()
            .zip(samples.iter().skip(1))
            .filter(|(a, b)| b.slot == a.slot + 1)
            .map(|(a, b)| b.seen_ms.saturating_sub(a.seen_ms))
            .collect();
        let observed_ms = median(gaps);

        let finalized = samples.iter().filter(|s| s.finalized).count() as u64;
        let txs: u64 = samples.iter().map(|s| s.txs as u64).sum();
        let gas: u64 = samples.iter().map(|s| s.gas).sum();
        let voters: u64 = samples
            .iter()
            .filter(|s| s.finalized)
            .map(|s| s.voters as u64)
            .sum();
        let could_vote: u64 = samples
            .iter()
            .filter(|s| s.finalized)
            .map(|s| s.validators as u64)
            .sum();
        let per_block_x100 = (txs * 100).checked_div(finalized).unwrap_or(0);
        let chain_seconds = n * SLOT_SECONDS;
        let tps_chain_x100 = (txs * 100).checked_div(chain_seconds).unwrap_or(0);
        let tps_observed_x100 = (txs * 100_000).checked_div(n * observed_ms).unwrap_or(0);

        Obj::new()
            .num("slot", now)
            .num("window", n)
            .num("slot_seconds", SLOT_SECONDS)
            .num("observed_slot_ms", observed_ms)
            .num("played", self.played)
            .num("finalized", self.finalized)
            .num("skipped", self.skipped)
            .num("finality_permille", permille(self.finalized, self.played))
            .num("recent_finality_permille", permille(finalized, n))
            .num("txs_per_block_x100", per_block_x100)
            .num(
                "block_fill_permille",
                permille(per_block_x100, MAX_TXS_PER_BLOCK as u64 * 100),
            )
            .num("max_txs_per_block", MAX_TXS_PER_BLOCK as u64)
            .num("gas_per_block", gas.checked_div(finalized).unwrap_or(0))
            .num("participation_permille", permille(voters, could_vote))
            .num("tps_chain_x100", tps_chain_x100)
            .num("tps_observed_x100", tps_observed_x100)
            .num("txs_total", explorer.txs_total)
            .num("txs_ok", explorer.txs_ok)
            .num("txs_failed", explorer.txs_failed)
            .big("fees_total", explorer.fees_total)
            .big("gas_total", explorer.gas_total)
            .num("chain_seconds", now * SLOT_SECONDS)
            .num("validators", chain.seats.voting_at(now) as u64)
            .num("accounts", chain.ledger.len() as u64)
            .num("contracts", chain.contracts.list().len() as u64)
            .num("blocks_recorded", explorer.blocks.len() as u64)
            .num(
                "oldest_recorded_slot",
                explorer.blocks.front().map_or(0, |b| b.slot),
            )
            .finish()
    }

    // ── The lookups ─────────────────────────────────────────────────────
    fn explorer_blocks(&self, request: &Request) -> Reply {
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>().map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let mut picked: Vec<&BlockRec> = self
            .explorer
            .blocks
            .iter()
            .rev()
            .filter(|b| b.slot < before)
            .take(want + 1)
            .collect();
        let more = picked.len() > want;
        picked.truncate(want);
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .raw(
                "blocks",
                &array(picked.iter().map(|b| self.block_json(b, false))),
            )
            .finish())
    }

    fn explorer_block(&self, request: &Request) -> Reply {
        let found = if let Some(slot) = request.param("slot") {
            let slot: u64 = slot.parse().map_err(|_| bad("slot"))?;
            self.explorer.block_at(slot)
        } else if let Some(hash) = request.param("hash") {
            let hash = parse_hash(hash).ok_or_else(|| bad("hash"))?;
            self.explorer.block_by_hash(&hash)
        } else {
            return Err("give a `slot` or a `hash`".to_string());
        };
        let rec = found.ok_or_else(|| {
            "that block is not recorded: it is older than this node remembers, a skipped slot, or not played yet".to_string()
        })?;
        Ok(Obj::new()
            .flag("ok", true)
            .raw("block", &self.block_json(rec, true))
            .finish())
    }

    fn explorer_txs(&self, request: &Request) -> Reply {
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>().map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let explorer = &self.explorer;
        let mut picked: Vec<&TxRec> = if let Some(who) = request.param("address") {
            let who = self.account_address(who)?;
            let mut seqs: Vec<u64> = explorer
                .by_address
                .get(&who)
                .map(|list| list.iter().rev().copied().collect())
                .unwrap_or_default();
            seqs.retain(|seq| *seq < before);
            seqs.iter()
                .filter_map(|seq| explorer.txs.get(seq))
                .take(want + 1)
                .collect()
        } else {
            explorer
                .txs
                .range(..before)
                .rev()
                .map(|(_, tx)| tx)
                .take(want + 1)
                .collect()
        };
        let more = picked.len() > want;
        picked.truncate(want);
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .raw("txs", &array(picked.iter().map(|t| self.tx_json(t))))
            .finish())
    }

    fn explorer_tx(&self, request: &Request) -> Reply {
        let id = parse_hash(need(request, "id")?).ok_or_else(|| bad("id"))?;
        let rec = self.explorer.tx_by_id(&id).ok_or_else(|| {
            "that transaction is not recorded: it is older than this node remembers, or it has not landed in a block yet".to_string()
        })?;
        let block = self
            .explorer
            .block_at(rec.slot)
            .map(|b| self.block_json(b, false));
        let mut out = Obj::new()
            .flag("ok", true)
            .raw("tx", &self.tx_json(rec))
            .raw("logs", &self.logs_json(&rec.report.outcome));
        if let Some(block) = block {
            out = out.raw("block", &block);
        }
        Ok(out.finish())
    }

    /// A name or a `0x` address, as the account it means.
    fn account_address(&self, text: &str) -> Result<Address, String> {
        let text = text.trim();
        if let Some(hex) = text.strip_prefix("0x") {
            return parse_address(hex);
        }
        let name = text.trim_start_matches('@').to_ascii_lowercase();
        if let Some(address) = super::streams::owner_of(self, &name) {
            return Ok(address);
        }
        self.net.address_of(&name).ok_or_else(|| {
            format!("`{text}` is not an account name, and not an address (0x and 40 hex digits)")
        })
    }

    fn explorer_address(&self, request: &Request) -> Reply {
        let address = self.account_address(need(request, "address")?)?;
        let chain = self.net.chain();
        let explorer = &self.explorer;
        let now = chain.next_slot();

        let (kind, name) = self.address_kind(chain, address);
        let mut out = Obj::new()
            .flag("ok", true)
            .raw("account", &self.party(address))
            .str("kind", kind)
            .big("balance", chain.ledger.balance(address))
            .num("nonce", chain.ledger.nonce(address));
        if let Some(name) = name {
            out = out.str("name", &name);
        }
        if let Some(seat) = chain.seats.get(address) {
            out = out.raw(
                "seat",
                &Obj::new()
                    .big("bond", seat.bond)
                    .flag("voting", chain.seats.active_at(address, now))
                    .finish(),
            );
            if let Some(release) = chain.seats.release_at(address) {
                out = out.num("release_at", release);
            }
        }
        if let Some(u) = chain.utility().get(&address) {
            out = out.raw(
                "utility",
                &Obj::new()
                    .num("votes", u.votes)
                    .num("proposals", u.proposals)
                    .num("txs_served", u.txs_served)
                    .num("missed_votes", u.missed_votes)
                    .num("missed_turns", u.missed_turns)
                    .num("points", u.points)
                    .big("earned", u.earned)
                    .big("earned_fees", u.earned_fees)
                    .finish(),
            );
        }
        if let Some((_, code, entries)) = chain
            .contracts
            .list()
            .into_iter()
            .find(|(contract, _, _)| *contract == address)
        {
            out = out.raw(
                "contract",
                &Obj::new()
                    .str("code", &hex(&code))
                    .str(
                        "runs",
                        if chain.contracts.is_program(address) {
                            "riscv"
                        } else {
                            "native"
                        },
                    )
                    .num("entries", entries as u64)
                    .finish(),
            );
        }
        let seqs: Vec<u64> = explorer
            .by_address
            .get(&address)
            .map(|list| list.iter().rev().copied().collect())
            .unwrap_or_default();
        let recorded: Vec<&TxRec> = seqs.iter().filter_map(|s| explorer.txs.get(s)).collect();
        out = out.num("tx_count", recorded.len() as u64).raw(
            "txs",
            &array(recorded.iter().take(ADDRESS_TXS).map(|t| self.tx_json(t))),
        );
        Ok(out.finish())
    }

    /// What sort of account an address is, and its name if it has one.
    fn address_kind(&self, chain: &Chain, address: Address) -> (&'static str, Option<String>) {
        if address == FEE_POOL {
            return ("chain", Some("fee pool".to_string()));
        }
        let name = self.name_of(address);
        if self.net.accounts().iter().any(|(_, a)| *a == address) {
            return ("validator", name);
        }
        if let Some((wallet, _)) = self.net.wallets().into_iter().find(|(_, a)| *a == address) {
            let kind = if self.net.is_system(&wallet) {
                "chain"
            } else {
                "wallet"
            };
            return (kind, name);
        }
        if chain.contracts.contains(address) {
            return ("contract", name);
        }
        ("account", name)
    }

    fn explorer_holders(&self, request: &Request) -> Reply {
        let coin = Coin::Native;
        let chain = self.net.chain();
        let issued = chain.ledger.issued_of(coin);
        let holders = chain.ledger.holders(coin);
        Ok(Obj::new()
            .flag("ok", true)
            .str("coin", coin.symbol())
            .big("issued", issued)
            .num("holders", holders.len() as u64)
            .raw(
                "top",
                &array(holders.iter().take(limit(request)).map(|(who, amount)| {
                    let share = (amount * 10_000)
                        .checked_div(issued)
                        .and_then(|share| u64::try_from(share).ok())
                        .unwrap_or(0);
                    Obj::new()
                        .raw("account", &self.party(*who))
                        .big("balance", *amount)
                        .num("share_x100", share)
                        .finish()
                })),
            )
            .finish())
    }

    fn explorer_search(&self, request: &Request) -> Reply {
        let q = need(request, "q")?.trim();
        let found = |kind: &str, id: String| {
            Ok(Obj::new()
                .flag("ok", true)
                .str("kind", kind)
                .str("id", &id)
                .finish())
        };
        let explorer = &self.explorer;
        if !q.is_empty() && q.bytes().all(|b| b.is_ascii_digit()) {
            let slot: u64 = q.parse().map_err(|_| bad("slot"))?;
            return match explorer.block_at(slot) {
                Some(_) => found("block", slot.to_string()),
                None => Err(format!("no block is recorded at slot {slot}")),
            };
        }
        if let Some(hash) = parse_hash(q) {
            if explorer.tx_by_id(&hash).is_some() {
                return found("tx", hex(&hash));
            }
            if let Some(block) = explorer.block_by_hash(&hash) {
                return found("block", block.slot.to_string());
            }
            return Err("no recorded block or transaction has that id".to_string());
        }
        match self.account_address(q) {
            Ok(address) => found("address", address.to_string()),
            Err(_) => Err(format!(
                "nothing matches `{q}`: try a slot number, a name, an address (0x and 40 hex digits) or a transaction or block id (0x and 64 hex digits)"
            )),
        }
    }
}

fn need<'a>(request: &'a Request, key: &str) -> Result<&'a str, String> {
    request.param(key).ok_or_else(|| format!("missing `{key}`"))
}

fn bad(what: &str) -> String {
    format!("`{what}` is not valid")
}

/// Runs the explorer call for this request, or `None` if it is not one.
pub fn handle(node: &Node, request: &Request) -> Option<Reply> {
    if request.method != "GET" {
        return None;
    }
    Some(match request.path.as_str() {
        "/api/explorer/blocks" => node.explorer_blocks(request),
        "/api/explorer/block" => node.explorer_block(request),
        "/api/explorer/txs" => node.explorer_txs(request),
        "/api/explorer/tx" => node.explorer_tx(request),
        "/api/explorer/address" => node.explorer_address(request),
        "/api/explorer/holders" => node.explorer_holders(request),
        "/api/explorer/search" => node.explorer_search(request),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_read_back_with_or_without_the_prefix() {
        let hash: Hash = std::array::from_fn(|i| i as u8);
        let text = hex(&hash);
        assert_eq!(text.len(), 66);
        assert_eq!(parse_hash(&text), Some(hash));
        assert_eq!(parse_hash(&text[2..]), Some(hash));
        assert_eq!(parse_hash(&format!("  {text} ")), Some(hash));
        assert_eq!(parse_hash("0x1234"), None);
        assert_eq!(parse_hash(&format!("0x{}", "zz".repeat(32))), None);
    }

    #[test]
    fn the_median_ignores_one_long_pause() {
        assert_eq!(median(vec![]), 0);
        assert_eq!(median(vec![300, 301, 299, 300, 60_000]), 300);
    }

    #[test]
    fn permille_never_divides_by_zero() {
        assert_eq!(permille(5, 0), 0);
        assert_eq!(permille(1, 4), 250);
        assert_eq!(permille(4, 4), 1000);
    }
}
