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
use super::index::{BlockRec, Index, SkipRec, SlashRec, TokenRec, TransferRec, TxRec};
use super::json::{array, Obj};
use super::state::Node;
use qwill_chain::{
    epoch_of, spaces_address, Chain, Coin, Finalized, Hash, SlotReport, SlotResult, TxKind,
    TxOutcome, TxReport, BLOCK_GAS_LIMIT, FEE_BASE, FEE_PER_DEPLOY_BYTE, FEE_PER_GAS, FEE_POOL,
    MAX_TXS_PER_BLOCK, MAX_TX_GAS, SLOTS_PER_EPOCH, SLOT_SECONDS,
};
use qwill_contracts::Address;
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

// ── Settings ────────────────────────────────────────────────────────────
/// Slots the speed and fill stats look back over.
#[path = "explorer_nfts.rs"]
mod nfts;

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

/// The explorer's running totals (see `Explorer::totals`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Totals {
    pub next_seq: u64,
    pub txs_total: u64,
    pub txs_ok: u64,
    pub txs_failed: u64,
    pub fees_total: u128,
    pub gas_total: u128,
}

pub struct Explorer {
    pub(super) index: Index,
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

    /// Over the recent window: slots, and how full final blocks were by
    /// transaction count and by gas (permille).
    pub fn recent_fill(&self) -> (u64, u64, u64) {
        let finals: Vec<&Sample> = self.window.iter().filter(|s| s.finalized).collect();
        let txs: u64 = finals.iter().map(|s| s.txs as u64).sum();
        let gas: u64 = finals.iter().map(|s| s.gas).sum();
        let n = finals.len() as u64;
        (
            self.window.len() as u64,
            permille(txs, n * MAX_TXS_PER_BLOCK as u64),
            permille(gas, n.saturating_mul(BLOCK_GAS_LIMIT)),
        )
    }

    /// Many slots are coming at once (a journal replay): write them together.
    /// The running totals, to save with a snapshot (`snapshots.rs`).
    pub fn totals(&self) -> Totals {
        Totals {
            next_seq: self.next_seq,
            txs_total: self.txs_total,
            txs_ok: self.txs_ok,
            txs_failed: self.txs_failed,
            fees_total: self.fees_total,
            gas_total: self.gas_total,
        }
    }

    /// Copies the index to `to` for a snapshot of the chain before `slot`.
    pub fn save_index(&mut self, to: &std::path::Path, slot: u64) -> Result<(), String> {
        self.index.save_copy(to, slot)
    }

    /// An explorer whose index is the copy `from` made at `slot`, with the
    /// totals saved alongside it.
    pub fn resume(
        dir: &std::path::Path,
        from: &std::path::Path,
        slot: u64,
        totals: &Totals,
    ) -> Result<Self, String> {
        let mut explorer = Self::with_index(Index::open_copy(dir, from, slot)?);
        explorer.next_seq = totals.next_seq;
        explorer.txs_total = totals.txs_total;
        explorer.txs_ok = totals.txs_ok;
        explorer.txs_failed = totals.txs_failed;
        explorer.fees_total = totals.fees_total;
        explorer.gas_total = totals.gas_total;
        Ok(explorer)
    }

    pub fn begin_batch(&mut self) {
        self.index.begin();
    }

    pub fn end_batch(&mut self) {
        self.index.commit();
    }

    /// Records one played slot. `seen_ms` is the node's clock, milliseconds
    /// since 1970.
    /// `chain` is the chain as this slot left it: new tokens' names are read
    /// from it.
    pub fn record(&mut self, report: &SlotReport, seen_ms: u64, chain: &Chain) {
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
        match &report.result {
            SlotResult::Finalized(done) => {
                let first_seq = self.next_seq;
                let mut fresh = self.record_block(report, done, seen_ms);
                // Collections made with the chain's NFT code are listed from
                // the start, before they mint anything.
                for (i, tx) in done.txs.iter().enumerate() {
                    if !matches!(
                        tx.outcome,
                        TxOutcome::Ok { .. } | TxOutcome::Deployed { .. }
                    ) {
                        continue;
                    }
                    for frame in tx
                        .calls
                        .iter()
                        .filter(|f| f.kind == qwill_contracts::FrameKind::Create)
                    {
                        let code = chain.contracts.code_of(frame.to);
                        let kind = if code == Some(qwill_chain::nft_code_hash()) {
                            super::index::KIND_NFT
                        } else if code == Some(qwill_chain::editions_code_hash()) {
                            super::index::KIND_EDITIONS
                        } else {
                            continue;
                        };
                        if self.index.add_collection(
                            frame.to,
                            kind,
                            first_seq + i as u64,
                            tx.sender,
                        ) {
                            fresh.push(frame.to);
                        }
                    }
                }
                // New tokens and new NFT collections; each table takes its own.
                for contract in fresh {
                    self.index
                        .set_token_metadata(contract, read_token_metadata(chain, contract));
                    self.index.set_collection_metadata(
                        contract,
                        nfts::read_collection_names(chain, contract),
                    );
                }
            }
            SlotResult::Skipped { leader, reason } => {
                self.index.add_skip(report.slot, *leader, reason, seen_ms);
            }
        }
    }

    /// Returns the tokens seen for the first time.
    fn record_block(
        &mut self,
        report: &SlotReport,
        done: &Finalized,
        seen_ms: u64,
    ) -> Vec<Address> {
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
        )
    }
}

/// What a token says it is: its `name`, `symbol` and `decimals` views (as
/// `ManagedToken` and the `Tokens` factory's tokens answer them), read
/// without changing anything. `None` if it does not answer all three, or
/// answers with something no page should show.
fn read_token_metadata(chain: &Chain, token: Address) -> Option<(String, String, u8)> {
    use qwill_contracts::{method, Reader};
    let ask = |method: u8| {
        chain
            .contracts
            .dry_run(token, Address::ZERO, chain.next_slot(), 200_000, &[method])
            .ok()?
            .result
            .ok()
    };
    let text = |method: u8| {
        let bytes = ask(method)?;
        let mut reader = Reader::new(&bytes);
        let text = std::str::from_utf8(reader.bytes().ok()?).ok()?.to_string();
        reader.end().ok()?;
        let fits = qwill_contracts::TokenMetadata {
            name: text.as_bytes().to_vec(),
            symbol: b"X".to_vec(),
            decimals: 0,
        }
        .check()
        .is_ok();
        fits.then_some(text)
    };
    let name = text(method::NAME)?;
    let symbol = text(method::SYMBOL)?;
    // A symbol must be what the factory allows too: letters and digits.
    let symbol_ok = (1..=qwill_contracts::MAX_TOKEN_SYMBOL_LEN).contains(&symbol.len())
        && symbol.bytes().all(|b| b.is_ascii_alphanumeric());
    let decimals = match ask(method::DECIMALS)?.as_slice() {
        [d] if *d <= qwill_contracts::MAX_TOKEN_DECIMALS => *d,
        _ => return None,
    };
    symbol_ok.then_some((name, symbol, decimals))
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
        (TxKind::Evidence { offender, .. }, outcome) => {
            who.push(*offender);
            if let TxOutcome::Slashed { correlated, .. } = outcome {
                who.extend(
                    correlated
                        .iter()
                        .map(|(seat, _)| *seat)
                        .filter(|s| s != offender),
                );
            }
        }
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
        TxKind::Evidence { .. } => "evidence",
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
        // A token says its symbol, and so does an NFT collection.
        let named = if address == qwill_chain::tokens_address() {
            named.str("name", "tokens")
        } else if address == qwill_chain::collections_address() {
            named.str("name", "collections")
        } else if let Some(symbol) = self.explorer.index.token(address).and_then(|t| t.symbol) {
            named.str("token", &symbol)
        } else {
            match self
                .explorer
                .index
                .collection(address)
                .and_then(|c| c.symbol)
            {
                Some(symbol) => named.str("collection", &symbol),
                None => named,
            }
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
            .big("fee", report.fee)
            .big("fee_burned", report.burned)
            .big("tip", report.tip);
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
            TxKind::Evidence { offender, slot } => out
                .raw("offender", &self.party(*offender))
                .num("offense_slot", *slot),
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
            TxOutcome::Slashed {
                taken,
                paid,
                burned,
                leaves_at,
                correlated,
                ..
            } => {
                let list: Vec<String> = correlated
                    .iter()
                    .map(|(who, amount)| {
                        Obj::new()
                            .raw("seat", &self.party(*who))
                            .big("amount", *amount)
                            .finish()
                    })
                    .collect();
                out.big("taken", *taken)
                    .big("paid", *paid)
                    .big("burned", *burned)
                    .num("leaves_at", *leaves_at)
                    .raw("correlated", &array(list))
            }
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

    /// Every event a transaction emitted, in order, by name with its fields
    /// (`Log` events keep their raw topics and data, for a page to decode
    /// with the contract's ABI).
    fn events_json(&self, outcome: &TxOutcome) -> String {
        use qwill_contracts::Event as E;
        let Some((events, emitters)) = events_of(outcome) else {
            return "[]".to_string();
        };
        array(
            events
                .iter()
                .zip(emitters)
                .enumerate()
                .map(|(i, (event, by))| {
                    let out = Obj::new()
                        .num("index", i as u64)
                        .raw("contract", &self.party(*by));
                    let (name, out) = match event {
                        E::OwnershipTransferred { previous, new } => (
                            "OwnershipTransferred",
                            out.raw("previous", &self.party(*previous))
                                .raw("new", &self.party(*new)),
                        ),
                        E::RoleGranted {
                            role,
                            account,
                            sender,
                        }
                        | E::RoleRevoked {
                            role,
                            account,
                            sender,
                        } => (
                            if matches!(event, E::RoleGranted { .. }) {
                                "RoleGranted"
                            } else {
                                "RoleRevoked"
                            },
                            out.str("role", &String::from_utf8_lossy(role.as_bytes()))
                                .raw("account", &self.party(*account))
                                .raw("sender", &self.party(*sender)),
                        ),
                        E::Paused { account } => {
                            ("Paused", out.raw("account", &self.party(*account)))
                        }
                        E::Unpaused { account } => {
                            ("Unpaused", out.raw("account", &self.party(*account)))
                        }
                        E::Transfer { from, to, amount } => (
                            "Transfer",
                            out.raw("from", &self.party(*from))
                                .raw("to", &self.party(*to))
                                .big("amount", *amount)
                                .raw("token", &self.token_label(*by)),
                        ),
                        E::Approval {
                            owner,
                            spender,
                            amount,
                        } => (
                            "Approval",
                            out.raw("owner", &self.party(*owner))
                                .raw("spender", &self.party(*spender))
                                .big("amount", *amount)
                                .raw("token", &self.token_label(*by)),
                        ),
                        E::SpaceCreated { id, owner } => (
                            "SpaceCreated",
                            out.num("space", *id).raw("owner", &self.party(*owner)),
                        ),
                        E::NameClaimed { owner } => {
                            ("NameClaimed", out.raw("owner", &self.party(*owner)))
                        }
                        E::Posted {
                            id,
                            author,
                            reply_to,
                        } => (
                            "Posted",
                            out.num("post", *id)
                                .raw("author", &self.party(*author))
                                .num("reply_to", *reply_to),
                        ),
                        E::MediaAdded { owner, size } => (
                            "MediaAdded",
                            out.raw("owner", &self.party(*owner)).num("size", *size),
                        ),
                        E::NftTransfer { from, to, id } => (
                            "NftTransfer",
                            self.nft_event_fields(
                                *by,
                                out.raw("from", &self.party(*from))
                                    .raw("to", &self.party(*to))
                                    .num("id", *id),
                            ),
                        ),
                        E::NftApproval {
                            owner,
                            approved,
                            id,
                        } => (
                            "NftApproval",
                            self.nft_event_fields(
                                *by,
                                out.raw("owner", &self.party(*owner))
                                    .raw("approved", &self.party(*approved))
                                    .num("id", *id),
                            ),
                        ),
                        E::ApprovalForAll {
                            owner,
                            operator,
                            approved,
                        } => (
                            "ApprovalForAll",
                            out.raw("owner", &self.party(*owner))
                                .raw("operator", &self.party(*operator))
                                .flag("approved", *approved),
                        ),
                        E::EditionTransfer {
                            operator,
                            from,
                            to,
                            id,
                            amount,
                        } => (
                            "EditionTransfer",
                            self.nft_event_fields(
                                *by,
                                out.raw("operator", &self.party(*operator))
                                    .raw("from", &self.party(*from))
                                    .raw("to", &self.party(*to))
                                    .num("id", *id)
                                    .big("amount", *amount),
                            ),
                        ),
                        E::UriSet { id } => {
                            ("UriSet", self.nft_event_fields(*by, out.num("id", *id)))
                        }
                        E::Log { topics, data } => (
                            "Log",
                            out.raw(
                                "topics",
                                &array(topics.iter().map(|t| format!("\"{}\"", hex(t)))),
                            )
                            .str("data", &hex(data)),
                        ),
                    };
                    out.str("name", name).finish()
                }),
        )
    }

    /// One call frame (see `qwill_contracts::Frame`).
    fn frame_json(&self, index: usize, frame: &qwill_contracts::Frame) -> String {
        let kind = match frame.kind {
            qwill_contracts::FrameKind::Call => "call",
            qwill_contracts::FrameKind::View => "view",
            qwill_contracts::FrameKind::Create => "create",
        };
        let mut out = Obj::new()
            .num("index", index as u64)
            .num("depth", u64::from(frame.depth))
            .str("kind", kind)
            .raw("from", &self.party(frame.from))
            .raw("to", &self.party(frame.to))
            .raw(
                "value",
                &array(frame.value.iter().map(|(asset, amount)| {
                    let coin = Coin::from_asset(*asset).map_or("?", |c| c.symbol());
                    Obj::new().str("coin", coin).big("amount", *amount).finish()
                })),
            )
            .num("input_len", u64::from(frame.input_len))
            .num("gas", frame.gas_used);
        if let Some(method) = frame.method {
            out = out.num("method", u64::from(method));
        }
        match frame.error {
            Some(code) => out
                .str("error", qwill_contracts::Error::code_name(code))
                .flag("ok", false),
            None => out.flag("ok", true),
        }
        .finish()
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
            .str("state_root", &hex(&rec.state_root))
            .raw("proposer", &self.party(rec.proposer))
            .num("time_ms", rec.time_ms)
            .num("seen_ms", rec.seen_ms)
            .num("txs", rec.tx_count as u64)
            .num("gas", rec.gas)
            .big("fees", rec.fees)
            .big("base_fee", rec.base_fee)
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
            .num("tokens", explorer.index.token_count())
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
            .raw(
                "calls",
                &array(
                    rec.report
                        .calls
                        .iter()
                        .enumerate()
                        .map(|(i, f)| self.frame_json(i, f)),
                ),
            )
            .raw("events", &self.events_json(&rec.report.outcome))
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
        // Tokens it holds, and the token's own numbers when it is one.
        let holdings = explorer.index.holdings(address);
        out = out
            .raw(
                "tokens",
                &array(holdings.iter().map(|(token, balance)| {
                    Obj::new()
                        .raw("token", &self.token_label(token.address))
                        .big("balance", *balance)
                        .finish()
                })),
            )
            .num(
                "token_transfer_count",
                explorer.index.token_transfer_count_of(address),
            )
            .num("internal_count", explorer.index.internal_count_of(address));
        if let Some(token) = explorer.index.token(address) {
            out = out.raw("token", &self.token_json(&token));
        }
        // NFTs it holds, and the collection's own numbers when it is one.
        out = out.raw("nfts", &self.nft_holdings_json(address));
        if let Some(collection) = explorer.index.collection(address) {
            out = out.raw("collection", &self.collection_json(&collection));
        }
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
        if let Ok(address) = self.account_address(q) {
            return found("address", address.to_string());
        }
        // Not an account: a token symbol, meaning the most widely held token
        // with it (accounts come first, so a token cannot take a name's place).
        if q.len() <= qwill_contracts::MAX_TOKEN_SYMBOL_LEN
            && q.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            if let Some(token) = explorer.index.tokens_by_symbol(q).first() {
                return found("token", token.address.to_string());
            }
        }
        // Then an NFT collection by name or symbol.
        if !q.is_empty() && q.len() <= qwill_contracts::MAX_TOKEN_NAME_LEN {
            if let Some(c) = explorer.index.collections_named(q).first() {
                return found("collection", c.address.to_string());
            }
        }
        match self.account_address(q) {
            Ok(address) => found("address", address.to_string()),
            Err(_) => Err(format!(
                "nothing matches `{q}`: try a slot number, a name, a token symbol, an address (0x and 40 hex digits) or a transaction or block id (0x and 64 hex digits)"
            )),
        }
    }
}

// ── Tokens, validators, epochs ──────────────────────────────────────────
impl Node {
    fn token_json(&self, t: &TokenRec) -> String {
        let mut out = Obj::new()
            .raw("token", &self.party(t.address))
            .big("supply", t.supply)
            .num("holders", t.holders)
            .num("transfers", t.transfers)
            .num("first_seq", t.first_seq);
        out = match (&t.name, &t.symbol, t.decimals) {
            (Some(name), Some(symbol), Some(decimals)) => out
                .str("name", name)
                .str("symbol", symbol)
                .num("decimals", u64::from(decimals)),
            _ => out
                .raw("name", "null")
                .raw("symbol", "null")
                .raw("decimals", "null"),
        };
        out = match t.creator {
            Some(creator) => out.raw("creator", &self.party(creator)),
            None => out.raw("creator", "null"),
        };
        out.finish()
    }

    /// A token in a list of transfers: just what labels the amount.
    fn token_label(&self, address: Address) -> String {
        let mut out = Obj::new().str("address", &address.to_string());
        if let Some(t) = self.explorer.index.token(address) {
            if let (Some(name), Some(symbol), Some(decimals)) = (t.name, t.symbol, t.decimals) {
                out = out
                    .str("name", &name)
                    .str("symbol", &symbol)
                    .num("decimals", u64::from(decimals));
            }
        }
        out.finish()
    }

    fn transfer_json(&self, x: &TransferRec) -> String {
        Obj::new()
            .num("seq", x.seq)
            .num("index", x.index as u64)
            .str("tx", &hex(&x.tx))
            .num("slot", x.slot)
            .num("time_ms", x.time_ms)
            .raw("token", &self.token_label(x.token))
            .raw("from", &self.party(x.from))
            .raw("to", &self.party(x.to))
            .big("amount", x.amount)
            .finish()
    }

    /// `GET /api/explorer/tokens?page=N&limit=N`: every token, most holders first.
    fn explorer_tokens(&self, request: &Request) -> Reply {
        let want = limit(request);
        let page = page(request)?;
        let index = &self.explorer.index;
        let mut found = index.tokens(page * want, want + 1);
        let more = found.len() > want;
        found.truncate(want);
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .num("total", index.token_count())
            .str("factory", &qwill_chain::tokens_address().to_string())
            .raw("tokens", &array(found.iter().map(|t| self.token_json(t))))
            .finish())
    }

    /// `GET /api/explorer/token?address=0x…`: one token, its biggest holders
    /// and latest transfers.
    fn explorer_token(&self, request: &Request) -> Reply {
        let address = self.account_address(need(request, "address")?)?;
        let index = &self.explorer.index;
        let token = index
            .token(address)
            .ok_or("that address has never moved a token: no Transfer events from it")?;
        let holders = index.token_holders(address, 0, 50);
        let transfers = index.token_transfers(Some(address), None, u64::MAX, 25);
        Ok(Obj::new()
            .flag("ok", true)
            .raw("token", &self.token_json(&token))
            .raw("holders", &self.holders_json(&token, &holders))
            .raw(
                "transfers",
                &array(transfers.iter().map(|x| self.transfer_json(x))),
            )
            .finish())
    }

    fn holders_json(&self, token: &TokenRec, holders: &[(Address, u128)]) -> String {
        array(holders.iter().map(|(who, balance)| {
            let share = (balance.saturating_mul(10_000))
                .checked_div(token.supply)
                .and_then(|s| u64::try_from(s).ok())
                .unwrap_or(0);
            Obj::new()
                .raw("account", &self.party(*who))
                .big("balance", *balance)
                .num("share_x100", share)
                .finish()
        }))
    }

    /// `GET /api/explorer/token_holders?address=0x…&page=N&limit=N`.
    fn explorer_token_holders(&self, request: &Request) -> Reply {
        let address = self.account_address(need(request, "address")?)?;
        let index = &self.explorer.index;
        let token = index.token(address).ok_or("not a token")?;
        let want = limit(request);
        let mut holders = index.token_holders(address, page(request)? * want, want + 1);
        let more = holders.len() > want;
        holders.truncate(want);
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .raw("holders", &self.holders_json(&token, &holders))
            .finish())
    }

    /// `GET /api/explorer/internal?address=0x…&before=SEQ&limit=N`: calls
    /// contracts made to or from `address` (not a transaction's own call),
    /// newest first, each with its transaction.
    fn explorer_internal(&self, request: &Request) -> Reply {
        let address = self.account_address(need(request, "address")?)?;
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>().map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let mut found = self
            .explorer
            .index
            .internal_calls(address, before, want + 1);
        let more = found.len() > want;
        found.truncate(want);
        let list = found.iter().filter_map(|(tx, i)| {
            let frame = tx.report.calls.get(*i)?;
            Some(
                Obj::new()
                    .str("tx", &hex(&tx.report.id))
                    .num("seq", tx.seq)
                    .num("slot", tx.slot)
                    .num("time_ms", tx.time_ms)
                    .raw("frame", &self.frame_json(*i, frame))
                    .finish(),
            )
        });
        let mut out = Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .raw("calls", &array(list));
        if let (true, Some((last, _))) = (more, found.last()) {
            out = out.num("next_before", last.seq);
        }
        Ok(out.finish())
    }

    /// `GET /api/explorer/token_transfers?token=0x…&address=0x…&before=SEQ&limit=N`:
    /// token transfers, newest first; of one token, and/or to or from one account.
    fn explorer_token_transfers(&self, request: &Request) -> Reply {
        let token = match request.param("token") {
            Some(t) if !t.is_empty() => Some(self.account_address(t)?),
            _ => None,
        };
        let address = match request.param("address") {
            Some(a) if !a.is_empty() => Some(self.account_address(a)?),
            _ => None,
        };
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>().map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let mut found = self
            .explorer
            .index
            .token_transfers(token, address, before, want + 1);
        let more = found.len() > want;
        found.truncate(want);
        let mut out = Obj::new().flag("ok", true).flag("more", more).raw(
            "transfers",
            &array(found.iter().map(|x| self.transfer_json(x))),
        );
        if let (true, Some(last)) = (more, found.last()) {
            // The next page starts below this transaction (its other events
            // were all shown: a page never splits a transaction's last one).
            out = out.num("next_before", last.seq);
        }
        Ok(out.finish())
    }

    /// What the chain and the index know about one validator.
    fn validator_stats_json(&self, who: Address) -> String {
        let chain = self.net.chain();
        let now = chain.next_slot();
        let mut out = Obj::new().raw("account", &self.party(who));
        out = match chain.seats.get(who) {
            Some(seat) => {
                let mut seat_json = Obj::new()
                    .big("bond", seat.bond)
                    .num("joins_at", seat.joins_at)
                    .flag("voting", chain.seats.active_at(who, now));
                if let Some(leaves) = seat.leaves_at {
                    seat_json = seat_json.num("leaves_at", leaves);
                }
                if let Some(offense) = seat.slashed_at {
                    seat_json = seat_json.num("slashed_at", offense);
                }
                if let Some(release) = chain.seats.release_at(who) {
                    seat_json = seat_json.num("release_at", release);
                }
                out.raw("seat", &seat_json.finish())
            }
            None => out.raw("seat", "null"),
        };
        if let Some(u) = chain.utility().get(&who) {
            let expected = u.votes + u.missed_votes;
            let turns = u.proposals + u.missed_turns;
            out = out
                .num("votes", u.votes)
                .num("missed_votes", u.missed_votes)
                .num("uptime_permille", permille(u.votes, expected))
                .num("proposals", u.proposals)
                .num("missed_turns", u.missed_turns)
                .num("proposal_permille", permille(u.proposals, turns))
                .num("txs_served", u.txs_served)
                .num("points", u.points)
                .big("earned", u.earned)
                .big("earned_fees", u.earned_fees);
        }
        if let Some(slot) = self.explorer.index.last_block_by(who) {
            out = out.num("last_block", slot);
        }
        out.finish()
    }

    /// `GET /api/explorer/validators`: every seat, and every account that
    /// has ever voted, most points first.
    fn explorer_validators(&self, _request: &Request) -> Reply {
        let chain = self.net.chain();
        let now = chain.next_slot();
        let mut who: Vec<Address> = chain.seats.iter().map(|(a, _)| a).collect();
        for address in chain.utility().keys() {
            if !who.contains(address) {
                who.push(*address);
            }
        }
        let points = |a: &Address| chain.utility().get(a).map_or(0, |u| u.points);
        who.sort_by(|a, b| points(b).cmp(&points(a)).then(a.cmp(b)));
        Ok(Obj::new()
            .flag("ok", true)
            .num("slot", now)
            .num("epoch", epoch_of(now))
            .num("voting", chain.seats.voting_at(now) as u64)
            .raw(
                "leader",
                &chain
                    .leader(now)
                    .map_or("null".to_string(), |l| self.party(l)),
            )
            .raw(
                "validators",
                &array(who.iter().map(|a| self.validator_stats_json(*a))),
            )
            .finish())
    }

    /// `GET /api/explorer/validator?address=0x…`: one validator, its latest
    /// blocks, missed turns and rewards.
    fn explorer_validator(&self, request: &Request) -> Reply {
        let who = self.account_address(need(request, "address")?)?;
        let chain = self.net.chain();
        if chain.seats.get(who).is_none() && !chain.utility().contains_key(&who) {
            return Err("that account has never held a seat".to_string());
        }
        let index = &self.explorer.index;
        let blocks = index.blocks_by(who, u64::MAX, 25);
        let missed = index.skips(Some(who), u64::MAX, 25);
        let rewards = index.rewards_of(who, u64::MAX, 25);
        let slashes = index.slashes(Some(who), u64::MAX, 25);
        Ok(Obj::new()
            .flag("ok", true)
            .raw("validator", &self.validator_stats_json(who))
            .raw(
                "slashes",
                &array(slashes.iter().map(|s| self.slash_json(s))),
            )
            .raw(
                "blocks",
                &array(blocks.iter().map(|b| self.block_json(b, false))),
            )
            .raw("missed", &array(missed.iter().map(|s| self.skip_json(s))))
            .raw(
                "rewards",
                &array(rewards.iter().map(|r| {
                    Obj::new()
                        .num("slot", r.slot)
                        .num("points", r.points)
                        .big("amount", r.amount)
                        .big("fees", r.fees)
                        .finish()
                })),
            )
            .finish())
    }

    fn skip_json(&self, s: &SkipRec) -> String {
        Obj::new()
            .num("slot", s.slot)
            .num("epoch", epoch_of(s.slot))
            .raw(
                "leader",
                &s.leader.map_or("null".to_string(), |l| self.party(l)),
            )
            .str("reason", &s.reason)
            .num("seen_ms", s.seen_ms)
            .finish()
    }

    fn slash_json(&self, s: &SlashRec) -> String {
        Obj::new()
            .num("seq", s.seq)
            .raw("seat", &self.party(s.who))
            .num("slot", s.slot)
            .num("offense_slot", s.offense_slot)
            .str(
                "reason",
                if s.correlated {
                    "correlated"
                } else {
                    "double_vote"
                },
            )
            .big("amount", s.amount)
            .big("paid", s.paid)
            .big("burned", s.amount - s.paid)
            .str("tx", &hex(&s.tx))
            .finish()
    }

    /// `GET /api/explorer/slashes?before=SEQ&limit=N`: every seat that lost
    /// part of its bond, newest first.
    fn explorer_slashes(&self, request: &Request) -> Reply {
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>().map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let mut found = self.explorer.index.slashes(None, before, want + 1);
        let more = found.len() > want;
        found.truncate(want);
        let total: u128 = found.iter().map(|s| s.amount - s.paid).sum();
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .big("burned_shown", total)
            .raw("slashes", &array(found.iter().map(|s| self.slash_json(s))))
            .finish())
    }

    /// `GET /api/explorer/skips?before=SLOT&limit=N`: slots with no final block.
    fn explorer_skips(&self, request: &Request) -> Reply {
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>().map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let mut found = self.explorer.index.skips(None, before, want + 1);
        let more = found.len() > want;
        found.truncate(want);
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .raw("skips", &array(found.iter().map(|s| self.skip_json(s))))
            .finish())
    }

    /// `GET /api/explorer/epochs?before=EPOCH&limit=N`: epochs, newest first,
    /// numbered as the chain numbers them (from 1; see `epoch_of`).
    fn explorer_epochs(&self, request: &Request) -> Reply {
        // The index counts epochs from 0.
        let before = request.param("before").map_or(Ok(u64::MAX), |v| {
            v.parse::<u64>()
                .map(|b| b.saturating_sub(1))
                .map_err(|_| bad("before"))
        })?;
        let want = limit(request);
        let now = self.net.chain().next_slot();
        let mut found = self
            .explorer
            .index
            .epochs(SLOTS_PER_EPOCH, before, want + 1);
        let more = found.len() > want;
        found.truncate(want);
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .num("current", epoch_of(now))
            .num("slots_per_epoch", SLOTS_PER_EPOCH)
            .raw(
                "epochs",
                &array(found.iter().map(|e| {
                    let number = e.epoch + 1;
                    Obj::new()
                        .num("epoch", number)
                        .num("first_slot", e.epoch * SLOTS_PER_EPOCH)
                        .num("blocks", e.blocks)
                        .num("skipped", e.skipped)
                        .num("txs", e.txs)
                        .big("fees", e.fees)
                        .big("minted", e.minted)
                        .num("first_ms", e.first_ms)
                        .num("last_ms", e.last_ms)
                        .flag("current", number == epoch_of(now))
                        .finish()
                })),
            )
            .finish())
    }
}

/// `page=N` (from 0).
fn page(request: &Request) -> Result<usize, String> {
    request
        .param("page")
        .map_or(Ok(0), |p| p.parse::<usize>().map_err(|_| bad("page")))
        .map(|p| p.min(100_000))
}

// ── Charts, fees, pending ───────────────────────────────────────────────
impl Node {
    /// `GET /api/explorer/series?bucket=hour|day&points=N`: what each hour
    /// (or day) of block time added up to, oldest first, empty stretches
    /// included, ending with the one under way.
    fn explorer_series(&self, request: &Request) -> Reply {
        let bucket_ms: u64 = match request.param("bucket").unwrap_or("hour") {
            "hour" => 3_600_000,
            "day" => 86_400_000,
            _ => return Err("`bucket` is hour or day".to_string()),
        };
        let points: u64 = request
            .param("points")
            .map_or(Ok(48), |p| p.parse::<u64>().map_err(|_| bad("points")))?
            .clamp(2, 400);
        let now = now_ms();
        let last = now / bucket_ms;
        let first = last.saturating_sub(points - 1);
        let index = &self.explorer.index;
        let found = index.buckets(bucket_ms, first * bucket_ms);
        // Supply at the end of each bucket: what is issued now, less what
        // was minted after it.
        let issued = self.net.chain().ledger.issued_of(Coin::Native);
        let mut after: u128 = index.minted_since(first * bucket_ms);
        let empty = super::index::BucketRec::default();
        // Before the first block there was no chain, so no supply to show.
        let born = index.first_block_ms().unwrap_or(u64::MAX);
        let mut out = Vec::new();
        for k in first..=last {
            let b = found.get(&k).unwrap_or(&empty);
            after = after.saturating_sub(b.minted);
            let played = b.blocks + b.skipped;
            out.push(
                Obj::new()
                    .num("start_ms", k * bucket_ms)
                    .num("blocks", b.blocks)
                    .num("skipped", b.skipped)
                    .num("txs", b.txs)
                    .big("fees", b.fees)
                    .big("minted", b.minted)
                    .big(
                        "supply",
                        if (k + 1) * bucket_ms <= born {
                            0
                        } else {
                            issued.saturating_sub(after)
                        },
                    )
                    .num("gas", b.gas)
                    .num("active", b.active)
                    .num("new_accounts", b.new_accounts)
                    .num("token_transfers", b.token_transfers)
                    .num("new_tokens", b.new_tokens)
                    .num(
                        "fill_permille",
                        permille(b.txs, b.blocks * MAX_TXS_PER_BLOCK as u64),
                    )
                    .num(
                        "gas_fill_permille",
                        permille(b.gas, b.blocks.saturating_mul(BLOCK_GAS_LIMIT)),
                    )
                    .num("finality_permille", permille(b.blocks, played))
                    .finish(),
            );
        }
        Ok(Obj::new()
            .flag("ok", true)
            .num("bucket_ms", bucket_ms)
            .num("now_ms", now)
            .raw("points", &array(out))
            .finish())
    }

    /// `GET /api/explorer/fees`: what sending costs, what recent
    /// transactions paid, and how full blocks are.
    fn explorer_fees(&self, _request: &Request) -> Reply {
        let recent = self.explorer.index.txs_before(u64::MAX, 500, None);
        let mut by_kind: std::collections::BTreeMap<&str, Vec<u128>> = Default::default();
        for tx in &recent {
            if tx.report.fee > 0 {
                by_kind
                    .entry(kind_name(&tx.report.kind))
                    .or_default()
                    .push(tx.report.fee);
            }
        }
        let paid = array(by_kind.into_iter().map(|(kind, mut fees)| {
            fees.sort_unstable();
            let total: u128 = fees.iter().sum();
            Obj::new()
                .str("kind", kind)
                .num("count", fees.len() as u64)
                .big("median", fees[fees.len() / 2])
                .big("average", total / fees.len() as u128)
                .big("lowest", fees[0])
                .big("highest", fees[fees.len() - 1])
                .finish()
        }));
        let stats = &self.explorer;
        let window = stats.recent_fill();
        Ok(Obj::new()
            .flag("ok", true)
            .raw(
                "schedule",
                &Obj::new()
                    .big("base", FEE_BASE)
                    .big("per_gas", FEE_PER_GAS)
                    .big("per_deploy_byte", FEE_PER_DEPLOY_BYTE)
                    .num("max_tx_gas", MAX_TX_GAS)
                    .num("block_gas_limit", BLOCK_GAS_LIMIT)
                    .num("max_txs_per_block", MAX_TXS_PER_BLOCK as u64)
                    .flag("market", true)
                    .big("base_fee", self.net.chain().base_fee())
                    .big("base_fee_floor", qwill_chain::BASE_FEE_FLOOR)
                    .finish(),
            )
            .raw("examples", &self.fee_examples())
            .num("sampled", recent.len() as u64)
            .raw("paid", &paid)
            .num("recent_slots", window.0)
            .num("recent_fill_permille", window.1)
            .num("recent_gas_fill_permille", window.2)
            .num("pending", self.net.mempool_len() as u64)
            .num("pending_max", qwill_chain::MAX_MEMPOOL as u64)
            .finish())
    }

    /// What common transactions cost, measured rather than guessed: a token
    /// made by a dry run of the factory, token transfers from what recent ones
    /// paid. A transfer's fee is fixed; a deploy's depends on its code.
    fn fee_examples(&self) -> String {
        // The price list is at the floor; the base fee scales all of it.
        let base_fee = self.net.chain().base_fee();
        let at_price = |at_floor: u128| at_floor * base_fee / qwill_chain::BASE_FEE_FLOOR;
        let mut out = vec![Obj::new()
            .str("what", "A transfer")
            .big("fee", at_price(FEE_BASE))
            .str("how", "fixed")
            .finish()];
        // The transactions behind the latest token transfers (a transfer
        // call moves one; a mint or a factory call is something else).
        let index = &self.explorer.index;
        let mut seen = std::collections::BTreeSet::new();
        let mut token_moves: Vec<u128> = index
            .token_transfers(None, None, u64::MAX, 200)
            .iter()
            .filter(|x| !x.from.is_zero() && !x.to.is_zero() && seen.insert(x.seq))
            .filter_map(|x| index.tx(x.seq))
            .filter(|tx| match &tx.report.kind {
                TxKind::Call { input, .. } => {
                    input.first() == Some(&qwill_contracts::method::TRANSFER)
                }
                _ => false,
            })
            .map(|tx| tx.report.fee)
            .collect();
        if !token_moves.is_empty() {
            token_moves.sort_unstable();
            out.push(
                Obj::new()
                    .str("what", "A token transfer")
                    .big("fee", token_moves[token_moves.len() / 2])
                    .str("how", &format!("median of the last {}", token_moves.len()))
                    .finish(),
            );
        }
        let chain = self.net.chain();
        let create = qwill_contracts::Writer::new()
            .byte(qwill_contracts::tokens_method::CREATE)
            .bytes(b"Example Token")
            .bytes(b"EXAMPLE")
            .byte(6)
            .amount(1_000_000_000_000)
            .finish();
        if let Ok(ran) = chain.contracts.dry_run(
            qwill_chain::tokens_address(),
            Address([1; qwill_contracts::ADDRESS_LEN]),
            chain.next_slot(),
            MAX_TX_GAS,
            &create,
        ) {
            if ran.result.is_ok() {
                out.push(
                    Obj::new()
                        .str("what", "Making a token")
                        .big(
                            "fee",
                            at_price(FEE_BASE + FEE_PER_GAS * u128::from(ran.gas_used)),
                        )
                        .str("how", &format!("measured now: {} gas", ran.gas_used))
                        .finish(),
                );
            }
        }
        out.push(
            Obj::new()
                .str("what", "Deploying a 16 KB contract")
                .big("fee", at_price(FEE_BASE + FEE_PER_DEPLOY_BYTE * 16_384))
                .str("how", "plus the gas its setup uses")
                .finish(),
        );
        array(out)
    }

    /// `GET /api/explorer/pending`: transactions waiting for a block, in the
    /// order they arrived (the order a proposer takes them in).
    fn explorer_pending(&self, request: &Request) -> Reply {
        let chain = self.net.chain();
        let want = limit(request).max(1);
        let all = self.net.pending();
        let list = all.iter().take(want).map(|tx| {
            let mut out = Obj::new().str("id", &hex(&tx.id()));
            match tx {
                qwill_chain::Tx::Announce(_) => out.str("kind", "announcement").finish(),
                qwill_chain::Tx::Evidence(evidence) => out
                    .str("kind", "evidence")
                    .raw("offender", &self.party(evidence.offender()))
                    .num("offense_slot", evidence.slot())
                    .finish(),
                qwill_chain::Tx::Signed(signed) => {
                    out = match signed.sender(chain.chain_id()) {
                        Ok(from) => out.raw("from", &self.party(from)),
                        Err(_) => out.raw("from", "null"),
                    };
                    out = out
                        .num("nonce", signed.nonce)
                        .big("fee_cap", qwill_chain::fee_cap(&signed.body));
                    match &signed.body {
                        qwill_chain::Body::Transfer { to, amount, coin } => out
                            .str("kind", "transfer")
                            .str("coin", coin.symbol())
                            .raw("to", &self.party(*to))
                            .big("amount", *amount),
                        qwill_chain::Body::Call {
                            contract,
                            gas_limit,
                            ..
                        }
                        | qwill_chain::Body::CallWith {
                            contract,
                            gas_limit,
                            ..
                        } => out
                            .str("kind", "call")
                            .raw("to", &self.party(*contract))
                            .num("gas_limit", *gas_limit),
                        qwill_chain::Body::Deploy {
                            gas_limit, code, ..
                        } => out
                            .str("kind", "deploy")
                            .num("bytes", code.len() as u64)
                            .num("gas_limit", *gas_limit),
                        qwill_chain::Body::Leave => out.str("kind", "leave"),
                        qwill_chain::Body::ProposeRuntime { code } => out
                            .str("kind", "propose_runtime")
                            .num("bytes", code.len() as u64),
                        qwill_chain::Body::ApproveRuntime { .. } => {
                            out.str("kind", "approve_runtime")
                        }
                    }
                    .finish()
                }
            }
        });
        Ok(Obj::new()
            .flag("ok", true)
            .num("count", all.len() as u64)
            .num("max", qwill_chain::MAX_MEMPOOL as u64)
            .num("next_slot", chain.next_slot())
            .raw("txs", &array(list))
            .finish())
    }
}

// ── Published sources ───────────────────────────────────────────────────
impl Node {
    /// A read-only call to the Sources contract.
    fn ask_sources(&self, input: &[u8]) -> Result<Vec<u8>, String> {
        let chain = self.net.chain();
        let ran = chain
            .contracts
            .dry_run(
                qwill_chain::sources_address(),
                Address::ZERO,
                chain.next_slot(),
                20_000_000,
                input,
            )
            .map_err(|e| e.to_string())?;
        ran.result.map_err(|e| e.to_string())
    }

    /// `GET /api/explorer/source?address=0x…&n=N`: the sources published
    /// for a contract, newest first, with who rebuilt each and what they got;
    /// and source `n` (default: the newest) in full: its files and its bundle
    /// (hex, what `qwill contract verify` rebuilds from).
    fn explorer_source(&self, request: &Request) -> Reply {
        use qwill_contracts::{sources_method as m, Reader, Writer};
        let contract = self.account_address(need(request, "address")?)?;
        let chain = self.net.chain();
        let deployed = chain.contracts.code_of(contract);
        let count = Reader::new(
            &self.ask_sources(&Writer::new().byte(m::COUNT_FOR).address(contract).finish())?,
        )
        .number()
        .map_err(|e| e.to_string())?;
        let mut sources = Vec::new();
        let mut ids = Vec::new();
        for n in (0..count).rev().take(20) {
            let id_bytes = self.ask_sources(
                &Writer::new()
                    .byte(m::SOURCE_OF)
                    .address(contract)
                    .number(n)
                    .finish(),
            )?;
            let id = u64::from_be_bytes(id_bytes.try_into().map_err(|_| "a bad source id")?);
            let info = self.ask_sources(&Writer::new().byte(m::INFO).number(id).finish())?;
            let mut r = Reader::new(&info);
            let read = |r: &mut Reader| -> Result<_, qwill_contracts::Error> {
                let (_contract, publisher) = (r.address()?, r.address()?);
                let code = r.bytes()?.to_vec();
                Ok((
                    publisher,
                    code,
                    r.number()?,
                    r.number()?,
                    r.number()?,
                    r.number()?,
                    r.number()?,
                ))
            };
            let (publisher, code, slot, size, matches, mismatches, attestations) =
                read(&mut r).map_err(|e: qwill_contracts::Error| e.to_string())?;
            let mut attesters = Vec::new();
            for i in 0..attestations.min(50) {
                let a = self.ask_sources(
                    &Writer::new()
                        .byte(m::ATTESTATION)
                        .number(id)
                        .number(i)
                        .finish(),
                )?;
                let mut r = Reader::new(&a);
                let (who, built, at) = (
                    r.address().map_err(|e| e.to_string())?,
                    r.bytes().map_err(|e| e.to_string())?.to_vec(),
                    r.number().map_err(|e| e.to_string())?,
                );
                attesters.push(
                    Obj::new()
                        .raw("account", &self.party(who))
                        .str("built", &hex(&built))
                        .flag("matches", built == code)
                        .num("slot", at)
                        .finish(),
                );
            }
            ids.push((n, id));
            sources.push(
                Obj::new()
                    .num("n", n)
                    .num("id", id)
                    .raw("publisher", &self.party(publisher))
                    .str("code", &hex(&code))
                    .flag(
                        "current",
                        deployed.as_ref().map(|d| &d[..]) == Some(&code[..]),
                    )
                    .num("slot", slot)
                    .num("size", size)
                    .num("matches", matches)
                    .num("mismatches", mismatches)
                    .raw("attestations", &array(attesters))
                    .finish(),
            );
        }
        let mut out = Obj::new()
            .flag("ok", true)
            .raw("contract", &self.party(contract))
            .raw(
                "deployed",
                &deployed.map_or("null".to_string(), |d| format!("\"{}\"", hex(&d))),
            )
            .flag("program", chain.contracts.is_program(contract))
            .num("count", count)
            .raw("sources", &array(sources));
        // One source in full.
        let wanted = match request.param("n") {
            Some(n) => Some(n.parse::<u64>().map_err(|_| bad("n"))?),
            None => count.checked_sub(1),
        };
        if let Some(n) = wanted {
            let id = ids
                .iter()
                .find(|(k, _)| *k == n)
                .map(|(_, id)| *id)
                .ok_or("no source with that number")?;
            let bundle = self.ask_sources(&Writer::new().byte(m::BUNDLE).number(id).finish())?;
            let bundle = Reader::new(&bundle)
                .bytes()
                .map_err(|e| e.to_string())?
                .to_vec();
            let files = qwill_contracts::decode_bundle(&bundle).map_err(|e| e.to_string())?;
            out = out.num("shown", n).str("bundle", &hex(&bundle)).raw(
                "files",
                &array(files.iter().map(|(path, text)| {
                    Obj::new()
                        .str("path", path)
                        .str("text", &String::from_utf8_lossy(text))
                        .finish()
                })),
            );
        }
        Ok(out.finish())
    }
}

// ── State proofs ────────────────────────────────────────────────────────
impl Node {
    /// `GET /api/snapshot/info`: what `GET /api/snapshot` would give: the
    /// slot it is for, the state root it adds up to, its size and hash.
    pub(super) fn snapshot_info(&mut self) -> Reply {
        let bytes = self.served_snapshot();
        let info = qwill_chain::SnapshotInfo::peek(&bytes).map_err(|e| e.to_string())?;
        Ok(Obj::new()
            .flag("ok", true)
            .str("network", info.network.name())
            .num("slot", info.next_slot)
            .str("state_root", &hex(&info.state_root))
            .str("head", &hex(&info.head))
            .num("bytes", bytes.len() as u64)
            .str(
                "hash",
                &hex(&qwill_chain::shake::<32>(
                    "qwill/snapshot-file/v1",
                    &[&bytes],
                )),
            )
            .num("every", self.save_every)
            .finish())
    }

    /// `GET /api/proof?section=ledger&key=0x…|name&storage=0x…`: what a key
    /// holds in the chain's state, with the proof that ties it to the state
    /// root (`Chain::prove`). The root is the state as the last slot left
    /// it: the next block, at `slot`, names it, so anyone can check the proof
    /// against that block once it is final (`qwill proof` does).
    /// `section` defaults to `ledger`. A key is hex (`0x…`), or for an
    /// address an account name; `storage` (a contract's storage key, hex)
    /// needs `section=contracts`.
    fn state_proof(&self, request: &Request) -> Reply {
        let section = request.param("section").unwrap_or("ledger");
        let key_text = need(request, "key")?;
        let key = if let Some(hex_text) = key_text.strip_prefix("0x").filter(|h| h.len() != 40) {
            crate::hex::decode(hex_text).map_err(|_| bad("key"))?
        } else {
            self.account_address(key_text)?.0.to_vec()
        };
        let storage = match request.param("storage") {
            Some(s) if !s.is_empty() => {
                Some(crate::hex::decode(s.trim_start_matches("0x")).map_err(|_| bad("storage"))?)
            }
            _ => None,
        };
        let chain = self.net.chain();
        let proof = chain
            .prove(section, &key, storage.as_deref())
            .ok_or("no such section (or, with storage, no such contract)")?;
        let root = chain.state_root();
        let mut out = Obj::new()
            .flag("ok", true)
            .str("root", &hex(&root))
            .num("slot", chain.next_slot())
            .str("head", &hex(&chain.head()))
            .str("section", section)
            .str("key", &hex(&key))
            .raw(
                "value",
                &proof
                    .value
                    .as_ref()
                    .map_or("null".to_string(), |v| format!("\"{}\"", hex(v))),
            )
            .flag("checks", qwill_chain::verify_state_proof(&root, &proof))
            .str("proof", &hex(&proof.encode()));
        if let Some(s) = &proof.storage {
            out = out.raw(
                "stored",
                &s.value
                    .as_ref()
                    .map_or("null".to_string(), |v| format!("\"{}\"", hex(v))),
            );
        }
        if section == "ledger" {
            if let Some(v) = proof.value.as_ref().filter(|v| v.len() == 24) {
                let balance = u128::from_be_bytes(v[..16].try_into().unwrap_or_default());
                let nonce = u64::from_be_bytes(v[16..].try_into().unwrap_or_default());
                out = out.big("balance", balance).num("nonce", nonce);
            } else {
                out = out.big("balance", 0).num("nonce", 0);
            }
        }
        Ok(out.finish())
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
        "/api/explorer/tokens" => node.explorer_tokens(request),
        "/api/explorer/token" => node.explorer_token(request),
        "/api/explorer/token_holders" => node.explorer_token_holders(request),
        "/api/explorer/token_transfers" => node.explorer_token_transfers(request),
        "/api/explorer/validators" => node.explorer_validators(request),
        "/api/explorer/validator" => node.explorer_validator(request),
        "/api/explorer/skips" => node.explorer_skips(request),
        "/api/explorer/slashes" => node.explorer_slashes(request),
        "/api/explorer/epochs" => node.explorer_epochs(request),
        "/api/explorer/series" => node.explorer_series(request),
        "/api/explorer/internal" => node.explorer_internal(request),
        "/api/explorer/source" => node.explorer_source(request),
        "/api/proof" => node.state_proof(request),
        "/api/explorer/fees" => node.explorer_fees(request),
        "/api/explorer/pending" => node.explorer_pending(request),
        "/api/explorer/nfts" => node.explorer_nfts(request),
        "/api/explorer/collection" => node.explorer_collection(request),
        "/api/explorer/nft" => node.explorer_nft(request),
        "/api/explorer/nft_transfers" => node.explorer_nft_transfers(request),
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
