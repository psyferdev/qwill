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
//!   land (`Explorer::record`) into an index (`index.rs`): a SQLite file next
//!   to the journal with `--data`, memory without. The index is rebuilt from
//!   the journal at start, so with `--data` the whole history survives a
//!   restart, with the same ids. **Nothing is capped.**
//! - **Two clocks.** `time_ms` is the block's own time, set by its proposer
//!   and checked by validators (see `Chain::check_block_time`): use it for
//!   "when". `seen_ms` is when this node played the slot; the speed stats use
//!   it, because they describe this node.
//! - **No floating point.** Rates are whole numbers: `…_permille` is parts per
//!   thousand, `…_x100` is hundredths, so 1,250 permille is 125.0% and 2,350 in
//!   `…_x100` is 23.50. The page does the formatting.
//! - The stats are part of `/api/state` (`"stats"`), so every page can use them.
//!   The lists are fetched on demand, because they are bigger.

use super::actions::{parse_address, Reply};
use super::http::Request;
use super::index::{BlockRec, Index, TxRec};
use super::json::{array, Obj};
use super::state::Node;
use qwill_chain::{
    epoch_of, spaces_address, Chain, Coin, Finalized, Hash, SlotReport, SlotResult, TxKind,
    TxOutcome, TxReport, FEE_POOL, MAX_TXS_PER_BLOCK, SLOT_SECONDS,
};
use qwill_contracts::Address;
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

// ── Settings ────────────────────────────────────────────────────────────
/// Slots the speed and fill stats look back over.
const WINDOW: usize = 60;
/// Page sizes for the lists.
const PAGE_DEFAULT: usize = 20;
const PAGE_MAX: usize = 100;
/// Most transactions shown on an address page.
const ADDRESS_TXS: usize = 50;

// ── What is recorded ────────────────────────────────────────────────────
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

pub struct Explorer {
    index: Index,
    next_seq: u64,
    window: VecDeque<Sample>,
    txs_total: u64,
    txs_ok: u64,
    txs_failed: u64,
    fees_total: u128,
    gas_total: u128,
}

impl Default for Explorer {
    fn default() -> Self {
        Self::with_index(Index::in_memory())
    }
}

impl Explorer {
    /// An explorer keeping its index in `dir/explorer.db` (`None`: memory).
    pub fn open(dir: Option<&std::path::Path>) -> Result<Self, String> {
        Index::open(dir).map(Self::with_index)
    }

    fn with_index(index: Index) -> Self {
        Self {
            index,
            next_seq: 0,
            window: VecDeque::new(),
            txs_total: 0,
            txs_ok: 0,
            txs_failed: 0,
            fees_total: 0,
            gas_total: 0,
        }
    }

    /// Many slots are coming at once (a journal replay): write them together.
    pub fn begin_batch(&mut self) {
        self.index.begin();
    }

    pub fn end_batch(&mut self) {
        self.index.commit();
    }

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
        self.next_seq += done.txs.len() as u64;
        for tx in &done.txs {
            self.txs_total += 1;
            match tx.outcome {
                TxOutcome::Failed { .. } | TxOutcome::Rejected { .. } => self.txs_failed += 1,
                _ => self.txs_ok += 1,
            }
        }
        self.fees_total += done.fees;
        self.gas_total += u128::from(done.gas_used);
        self.index.add_block(
            report.slot,
            report.validators,
            done,
            first_seq,
            seen_ms,
            involved,
        );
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

/// A transaction's events and the contract that emitted each, if it ran.
fn events_of(outcome: &TxOutcome) -> Option<(&Vec<qwill_contracts::Event>, &Vec<Address>)> {
    match outcome {
        TxOutcome::Ok {
            events, emitters, ..
        }
        | TxOutcome::Deployed {
            events, emitters, ..
        } => Some((events, emitters)),
        _ => None,
    }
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
    /// newest first, from every transaction on record.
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
        let hits = self.explorer.index.logs(before, limit, contract, topic);
        let mut found = Vec::new();
        let mut last_seq = None;
        let mut rec: Option<TxRec> = None;
        for hit in hits {
            if rec.as_ref().is_none_or(|r| r.seq != hit.seq) {
                rec = self.explorer.index.tx(hit.seq);
            }
            let Some(rec) = rec.as_ref() else { continue };
            let Some((qwill_contracts::Event::Log { topics, data }, emitter)) =
                events_of(&rec.report.outcome).and_then(|(events, emitters)| {
                    Some((events.get(hit.index)?, *emitters.get(hit.index)?))
                })
            else {
                continue;
            };
            found.push(
                Obj::new()
                    .num("seq", rec.seq)
                    .num("slot", rec.slot)
                    .num("time_ms", rec.time_ms)
                    .str("tx", &hex(&rec.report.id))
                    .num("index", hit.index as u64)
                    .raw("contract", &self.party(emitter))
                    .raw(
                        "topics",
                        &array(topics.iter().map(|t| format!("\"{}\"", hex(t)))),
                    )
                    .str("data", &crate::hex::encode(data))
                    .finish(),
            );
            last_seq = Some(rec.seq);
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
            .num("time_ms", rec.time_ms)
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
        let Some((events, emitters)) = events_of(outcome) else {
            return "[]".to_string();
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
            .num("time_ms", rec.time_ms)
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
            let index = &self.explorer.index;
            let txs = index.txs_of(rec);
            let txs = txs.iter().map(|tx| self.tx_json(tx));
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
            // The nearest final blocks either side (skipped slots have none).
            out = match index.prev_slot(rec.slot) {
                Some(slot) => out.num("prev_slot", slot),
                None => out,
            };
            out = match index.next_slot(rec.slot) {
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
            .num("blocks_recorded", explorer.index.blocks())
            .num("oldest_recorded_slot", explorer.index.oldest().unwrap_or(0))
            .finish()
    }

    // ── The lookups ─────────────────────────────────────────────────────
    fn explorer_blocks(&self, request: &Request) -> Reply {
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>().map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let mut picked = self.explorer.index.blocks_before(before, want + 1);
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
            self.explorer.index.block_at(slot)
        } else if let Some(hash) = request.param("hash") {
            let hash = parse_hash(hash).ok_or_else(|| bad("hash"))?;
            self.explorer.index.block_by_hash(&hash)
        } else {
            return Err("give a `slot` or a `hash`".to_string());
        };
        let rec = found.ok_or_else(|| {
            "there is no block there: a skipped slot, or one not played yet".to_string()
        })?;
        Ok(Obj::new()
            .flag("ok", true)
            .raw("block", &self.block_json(&rec, true))
            .finish())
    }

    fn explorer_txs(&self, request: &Request) -> Reply {
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>().map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let who = match request.param("address") {
            Some(who) => Some(self.account_address(who)?),
            None => None,
        };
        let mut picked = self.explorer.index.txs_before(before, want + 1, who);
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
        let rec =
            self.explorer.index.tx_by_id(&id).ok_or_else(|| {
                "no transaction with that id has landed in a block (yet)".to_string()
            })?;
        let block = self
            .explorer
            .index
            .block_at(rec.slot)
            .map(|b| self.block_json(&b, false));
        let mut out = Obj::new()
            .flag("ok", true)
            .raw("tx", &self.tx_json(&rec))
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
        let recent = explorer
            .index
            .txs_before(u64::MAX, ADDRESS_TXS, Some(address));
        out = out
            .num("tx_count", explorer.index.tx_count_of(address))
            .raw("txs", &array(recent.iter().map(|t| self.tx_json(t))));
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
            return match explorer.index.block_at(slot) {
                Some(_) => found("block", slot.to_string()),
                None => Err(format!("no block at slot {slot}")),
            };
        }
        if let Some(hash) = parse_hash(q) {
            if explorer.index.tx_by_id(&hash).is_some() {
                return found("tx", hex(&hash));
            }
            if let Some(block) = explorer.index.block_by_hash(&hash) {
                return found("block", block.slot.to_string());
            }
            return Err("no block or transaction has that id".to_string());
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
