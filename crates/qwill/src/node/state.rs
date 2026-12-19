//! The node's state, and how it is turned into JSON for the front end.
//!
//! `Node` wraps the devnet with what a web page needs and a devnet does not
//! keep: a short history of slots, the pace, a pause switch, and a version
//! number that goes up whenever anything changes (the page watches it).
//!
//! Dev notes:
//! - **Everything the page shows comes from `snapshot`.** One JSON document,
//!   rebuilt on demand. The page never has to merge partial updates, so it
//!   cannot drift out of step with the chain. At devnet sizes (a few
//!   validators, 120 slots of history) it is a few tens of kilobytes.
//! - History is stored already rendered (one JSON string per slot), because a
//!   slot never changes once final.
//! - Names (`alice`, a wallet's name) are only a display layer. The chain
//!   knows addresses; `Log` turns them into names.

use super::explorer::{now_ms, Explorer};
use super::json::{array, quote, Obj};
use super::store::Store;
use crate::log::{Log, Style};
use qwill_chain::{
    epoch_age, epoch_of, next_epoch_start, Chain, Devnet, Input, SlotReport, SlotResult,
    COIN_DECIMALS, COIN_NAME, COIN_SYMBOL, COIN_UNIT, FAUCET_AMOUNT, FAUCET_COOLDOWN_SLOTS,
    FEE_BASE, FEE_PER_DEPLOY_BYTE, FEE_PER_GAS, MAX_SEATS, MAX_TXS_PER_BLOCK, MAX_WALLETS,
    MIN_ACTIVATION_DELAY, MIN_SEATS, POINTS_PER_TX, POINTS_PROPOSE, POINTS_VOTE, SLOTS_PER_EPOCH,
    SLOTS_PER_YEAR, SLOT_SECONDS,
};
use qwill_contracts::Address;
use std::collections::VecDeque;

// ── Settings ────────────────────────────────────────────────────────────
/// Slots kept in memory, and the most the page can ask for.
/// Public nodes: minutes between faucet taps from one visitor.
const FAUCET_IP_MINUTES: u64 = 30;
/// Public nodes: gas one visitor's free dry runs (`/api/contract/read` and
/// `quote`) may use per minute. They run on the thread that plays slots, so
/// without a budget one client could keep the node from producing blocks
/// (QW-08). Ten full-size quotes a minute.
const DRY_RUN_GAS_PER_MINUTE: u64 = 50_000_000;
const HISTORY: usize = 300;
/// Slots sent in each snapshot (enough for a chart, small enough to be quick).
const SNAPSHOT_SLOTS: usize = 120;
/// Upcoming events listed on the validators page.
const UPCOMING: usize = 12;

pub struct Node {
    pub net: Devnet,
    /// The terminal log (coloured on a terminal).
    terminal: Log,
    /// Plain text for the page.
    web: Log,
    history: VecDeque<String>,
    /// What the explorer pages read (see `explorer.rs`).
    pub(super) explorer: Explorer,
    pub paused: bool,
    pub pace_ms: u64,
    /// Goes up on every change. The page re-reads the snapshot when it moves.
    pub version: u64,
    pub(super) played: u64,
    pub(super) finalized: u64,
    pub(super) skipped: u64,
    /// Slots the node plays by itself before it stops (`None` = forever).
    limit: Option<u64>,
    /// Terminal log text not printed yet. Printing happens outside the lock.
    outbox: Vec<String>,
    /// Where the chain is kept between runs (`--data`), if anywhere.
    pub(super) store: Option<Store>,
    /// Spaces being written, shown in the editor's preview (see `spaces.rs`).
    pub(super) previews: std::collections::HashMap<String, super::spaces::Preview>,
    /// Public nodes: when each visitor last used the faucet.
    faucet_visits: std::collections::HashMap<std::net::IpAddr, std::time::Instant>,
    /// Public nodes: each visitor's dry-run gas in the current minute.
    dry_runs: std::collections::HashMap<std::net::IpAddr, (std::time::Instant, u64)>,
    /// The chain's next slot at the last save (`snapshots.rs`).
    saved_at: u64,
    /// Slots between saves.
    pub(super) save_every: u64,
    /// The chain snapshot `GET /api/snapshot` serves, made at each save.
    served: Option<std::sync::Arc<Vec<u8>>>,
}

impl Node {
    pub fn new(net: Devnet, quiet: bool, pace_ms: u64, limit: Option<u64>) -> Self {
        let network = net.network();
        let mut terminal = Log::new(Style::detect(), quiet).for_network(network);
        let mut web = Log::new(Style::plain(), false).for_network(network);
        for (name, address) in net.accounts() {
            terminal.name(address, &name);
            web.name(address, &name);
        }
        Self {
            net,
            terminal,
            web,
            history: VecDeque::new(),
            explorer: Explorer::default(),
            paused: false,
            pace_ms,
            version: 1,
            played: 0,
            finalized: 0,
            skipped: 0,
            limit,
            outbox: Vec::new(),
            store: None,
            faucet_visits: std::collections::HashMap::new(),
            dry_runs: std::collections::HashMap::new(),
            previews: std::collections::HashMap::new(),
            saved_at: 0,
            save_every: super::snapshots::EVERY,
            served: None,
        }
    }

    /// Takes the counts a save recorded (the explorer's come with its index).
    pub(super) fn resumed_from(&mut self, saved: &super::snapshots::Saved) {
        self.played = saved.played;
        self.finalized = saved.finalized;
        self.skipped = saved.skipped;
        self.saved_at = saved.slot;
    }

    /// Every `snapshots::EVERY` slots: a new chain snapshot to serve and,
    /// with `--data`, a save to start from. A save that fails is reported
    /// and the node goes on: the journal is still the record.
    pub(super) fn maybe_save(&mut self) {
        let slot = self.net.chain().next_slot();
        if slot < self.saved_at + self.save_every {
            return;
        }
        self.saved_at = slot;
        self.served = Some(std::sync::Arc::new(self.net.chain().snapshot()));
        let Some(store) = &self.store else {
            return;
        };
        let (inputs, prefix) = store.position();
        let dir = store.dir().to_path_buf();
        let saved = super::snapshots::Saved {
            inputs,
            prefix,
            slot,
            played: self.played,
            finalized: self.finalized,
            skipped: self.skipped,
            totals: self.explorer.totals(),
            devnet: self.net.save(),
        };
        if let Err(e) = super::snapshots::write(&dir, &saved, &mut self.explorer) {
            self.outbox
                .push(format!("qwill devnet: could not save a snapshot: {e}\n"));
        }
    }

    /// The chain snapshot to serve: the one made at the last save, or one
    /// made now if there has been none yet.
    pub(super) fn served_snapshot(&mut self) -> std::sync::Arc<Vec<u8>> {
        if self.served.is_none() {
            self.served = Some(std::sync::Arc::new(self.net.chain().snapshot()));
        }
        self.served.clone().expect("just made")
    }

    /// A public node's faucet: one tap per visitor per `FAUCET_IP_MINUTES`.
    /// A request with no known sender is refused rather than let through.
    /// Returns the visitor, to `faucet_used` once the tap went through.
    pub(super) fn faucet_gate(
        &mut self,
        client: Option<std::net::IpAddr>,
    ) -> Result<std::net::IpAddr, String> {
        let who = visitor(client.ok_or("the faucet cannot tell who is asking")?);
        let wait = std::time::Duration::from_secs(FAUCET_IP_MINUTES * 60);
        let now = std::time::Instant::now();
        self.faucet_visits
            .retain(|_, at| now.duration_since(*at) < wait);
        if let Some(at) = self.faucet_visits.get(&who) {
            let left = wait
                .saturating_sub(now.duration_since(*at))
                .as_secs()
                .div_ceil(60);
            return Err(format!(
                "the faucet already gave to you; try again in {left} min"
            ));
        }
        Ok(who)
    }

    pub(super) fn faucet_used(&mut self, who: std::net::IpAddr) {
        self.faucet_visits.insert(who, std::time::Instant::now());
    }

    /// On a public node, whether this visitor may run another free dry run.
    /// `Ok(None)` on a private node, where nothing is counted.
    pub(super) fn dry_run_gate(
        &mut self,
        client: Option<std::net::IpAddr>,
    ) -> Result<Option<std::net::IpAddr>, String> {
        if !super::http::access().public {
            return Ok(None);
        }
        let who = visitor(client.ok_or("the node cannot tell who is asking")?);
        let now = std::time::Instant::now();
        let minute = std::time::Duration::from_secs(60);
        self.dry_runs
            .retain(|_, (since, _)| now.duration_since(*since) < minute);
        if let Some((since, spent)) = self.dry_runs.get(&who) {
            if *spent >= DRY_RUN_GAS_PER_MINUTE {
                let left = minute.saturating_sub(now.duration_since(*since)).as_secs() + 1;
                return Err(format!(
                    "too many simulated calls from you; try again in {left} s"
                ));
            }
        }
        Ok(Some(who))
    }

    /// Counts a dry run's gas against its visitor (see `dry_run_gate`).
    pub(super) fn dry_run_used(&mut self, who: Option<std::net::IpAddr>, gas: u64) {
        if let Some(who) = who {
            let entry = self
                .dry_runs
                .entry(who)
                .or_insert_with(|| (std::time::Instant::now(), 0));
            entry.1 = entry.1.saturating_add(gas);
        }
    }

    /// Whether the node should keep playing slots by itself.
    pub fn should_play(&self) -> bool {
        !self.paused && self.limit.is_none_or(|limit| self.played < limit)
    }

    /// Plays one slot. Its terminal log text waits in the outbox.
    pub fn step(&mut self) {
        let report = self.net.step();
        self.absorb(&report, now_ms());
        let text = self.terminal.slot(&report);
        self.outbox.push(text);
    }

    /// Plays a journal again (see `store.rs`). Returns how many slots it
    /// replayed. Nothing is printed per slot; the explorer and the history
    /// fill up as if the slots had just been played, with their old times.
    pub fn replay(&mut self, inputs: &[Input]) -> Result<u64, String> {
        self.explorer.begin_batch();
        let replayed = self.replay_inputs(inputs);
        self.explorer.end_batch();
        replayed
    }

    fn replay_inputs(&mut self, inputs: &[Input]) -> Result<u64, String> {
        let mut slots = 0;
        for (line, input) in inputs.iter().enumerate() {
            let report = self.net.replay(input).map_err(|e| {
                format!(
                    "the journal does not fit the chain at input {} ({}): {e}",
                    line + 1,
                    input.to_line().chars().take(60).collect::<String>()
                )
            })?;
            if let (Some(report), Input::Step { seen_ms, .. }) = (report, input) {
                self.absorb(&report, *seen_ms);
                slots += 1;
            }
        }
        // Accounts made during the replay get their names in the logs.
        let named: Vec<(String, Address)> = self
            .net
            .accounts()
            .into_iter()
            .chain(self.net.wallets())
            .collect();
        for (name, address) in named {
            self.name(address, &name);
        }
        Ok(slots)
    }

    /// Writes what happened since the last call to the journal, if there is
    /// one. `sync` waits for the disk (done once per slot).
    pub fn persist(&mut self, sync: bool) -> Result<(), String> {
        let inputs = self.net.take_inputs();
        match &mut self.store {
            Some(store) if !inputs.is_empty() || sync => store.append(&inputs, sync),
            _ => Ok(()),
        }
    }

    /// Counts a played slot and keeps it for the pages.
    fn absorb(&mut self, report: &SlotReport, seen_ms: u64) {
        self.explorer.record(report, seen_ms, self.net.chain());
        self.played += 1;
        match &report.result {
            SlotResult::Finalized(_) => self.finalized += 1,
            SlotResult::Skipped { .. } => self.skipped += 1,
        }
        let record = self.slot_json(report);
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(record);
        self.version += 1;
    }

    /// Takes the terminal text waiting to be printed.
    pub fn take_outbox(&mut self) -> Vec<String> {
        std::mem::take(&mut self.outbox)
    }

    /// The name the node was told for an address, if any.
    pub fn name_of(&self, address: Address) -> Option<String> {
        self.web.name_of(address)
    }

    /// Introduces a new account name to both logs.
    pub fn name(&mut self, address: Address, name: &str) {
        self.terminal.name(address, name);
        self.web.name(address, name);
    }

    /// Something changed that is not a slot (a wallet, a queued transaction).
    pub fn touch(&mut self) {
        self.version += 1;
    }

    pub fn banner(&self, config: &qwill_chain::Config) -> String {
        self.terminal.banner(config, &self.net.accounts())
    }

    // ── One slot as JSON ────────────────────────────────────────────────
    fn slot_json(&self, report: &SlotReport) -> String {
        let names = |list: &[Address]| array(list.iter().map(|a| quote(&self.web.who(*a))));
        let base = Obj::new()
            .num("slot", report.slot)
            .num("epoch", epoch_of(report.slot))
            .num("validators", report.validators as u64)
            .raw("activated", &names(&report.activated));
        match &report.result {
            SlotResult::Finalized(done) => {
                let txs = array(done.txs.iter().map(|tx| {
                    let (worked, text) = self.web.tx_text(tx);
                    let kind = match tx.kind {
                        qwill_chain::TxKind::Transfer { .. } => "transfer",
                        qwill_chain::TxKind::Call { .. } => "call",
                        qwill_chain::TxKind::Announce => "announce",
                        qwill_chain::TxKind::Leave => "leave",
                        qwill_chain::TxKind::Deploy { .. } => "deploy",
                        qwill_chain::TxKind::ProposeRuntime { .. } => "propose_runtime",
                        qwill_chain::TxKind::ApproveRuntime { .. } => "approve_runtime",
                        qwill_chain::TxKind::Evidence { .. } => "evidence",
                    };
                    Obj::new()
                        .str(
                            "sender",
                            &tx.sender.map_or(String::new(), |a| self.web.who(a)),
                        )
                        .str("kind", kind)
                        .big("fee", tx.fee)
                        .flag("ok", worked)
                        .str("text", &text)
                        .finish()
                }));
                let rewards = array(done.rewards.iter().map(|reward| {
                    Obj::new()
                        .str("who", &self.web.who(reward.who))
                        .num("points", reward.points)
                        .big("amount", reward.amount)
                        .big("fees", reward.fees)
                        .finish()
                }));
                let released = array(done.released.iter().map(|bond| {
                    Obj::new()
                        .str("who", &self.web.who(bond.who))
                        .big("amount", bond.amount)
                        .finish()
                }));
                base.str("result", "final")
                    .str("proposer", &self.web.who(done.proposer))
                    .num("voters", done.voters.len() as u64)
                    .raw("absent", &names(&done.absent))
                    .num("bad_votes", done.bad_votes as u64)
                    .num("gas", done.gas_used)
                    .big("fees", done.fees)
                    .big("base_fee", done.base_fee)
                    .raw("txs", &txs)
                    .raw("rewards", &rewards)
                    .raw("released", &released)
                    .finish()
            }
            SlotResult::Skipped { leader, reason } => base
                .str("result", "skip")
                .str("leader", &leader.map_or(String::new(), |a| self.web.who(a)))
                .str("reason", &reason.to_string())
                .finish(),
        }
    }

    // ── The whole picture ───────────────────────────────────────────────
    pub fn snapshot(&self) -> String {
        let chain = self.net.chain();
        let now = chain.next_slot();
        let skip = self.history.len().saturating_sub(SNAPSHOT_SLOTS);
        let slots = array(self.history.iter().skip(skip).cloned());

        let validators = array(
            self.net
                .accounts()
                .iter()
                .map(|(name, address)| self.validator_json(chain, name, *address, now)),
        );
        let wallets = array(self.net.wallets().iter().map(|(name, address)| {
            // The chain's own wallets (the faucet, the rehearsal's allocation
            // pools) are shown, but nobody can send from them by hand.
            let kind = if self.net.is_system(name) {
                "chain"
            } else {
                "wallet"
            };
            let account = self.account_json(chain, name, *address, kind);
            match self.net.faucet_ready_at(*address) {
                Some(slot) => account.num("faucet_ready_at", slot),
                None => account,
            }
            .finish()
        }));

        Obj::new()
            .num("version", self.version)
            .flag("running", self.should_play())
            .flag("paused", self.paused)
            .num("pace_ms", self.pace_ms)
            .num("slot", now)
            .str("network", self.net.network().name())
            .flag("public", super::http::access().public)
            .str(
                "ipfs_gateway",
                super::http::access().ipfs_gateway.as_deref().unwrap_or(""),
            )
            .raw("coin", &self.coin_json())
            .raw("stats", &self.stats_json())
            .raw("params", &params_json(chain, now))
            .raw("seats", &self.seats_json(chain, now))
            .raw("chain", &self.chain_json(chain))
            .str(
                "next_leader",
                &chain.leader(now).map_or(String::new(), |a| self.web.who(a)),
            )
            .raw("epoch", &epoch_json(now))
            .raw("upcoming", &self.upcoming_json(chain, now))
            .raw("validators", &validators)
            .raw("wallets", &wallets)
            .raw("slots", &slots)
            .finish()
    }

    /// The native coin: what amounts in this API are counted in.
    fn coin_json(&self) -> String {
        Obj::new()
            .str("name", COIN_NAME)
            .str("symbol", COIN_SYMBOL)
            .num("decimals", u64::from(COIN_DECIMALS))
            .num("unit", COIN_UNIT as u64)
            .finish()
    }

    fn chain_json(&self, chain: &Chain) -> String {
        let head: String = chain.head().iter().map(|b| format!("{b:02x}")).collect();
        let contracts = array(
            chain
                .contracts
                .list()
                .iter()
                .map(|(address, code, entries)| {
                    let hash: String = code.iter().take(8).map(|b| format!("{b:02x}")).collect();
                    Obj::new()
                        .str("name", &self.web.who(*address))
                        .str("address", &address.to_string())
                        .str("code", &hash)
                        .str(
                            "runs",
                            if chain.contracts.is_program(*address) {
                                "riscv"
                            } else {
                                "native"
                            },
                        )
                        .num("entries", *entries as u64)
                        .finish()
                }),
        );
        Obj::new()
            .str("head", &head)
            .num("played", self.played)
            .num("finalized", self.finalized)
            .num("skipped", self.skipped)
            .big("issued", chain.ledger.issued())
            .big("bonded", chain.seats.bonded())
            .num("mempool", self.net.mempool_len() as u64)
            .raw("contracts", &contracts)
            .finish()
    }

    fn account_json(&self, chain: &Chain, name: &str, address: Address, kind: &str) -> Obj {
        Obj::new()
            .str("name", name)
            .str("kind", kind)
            .str("address", &address.to_string())
            .big("coins", chain.ledger.balance(address))
            .num("nonce", chain.ledger.nonce(address))
    }

    fn validator_json(&self, chain: &Chain, name: &str, address: Address, now: u64) -> String {
        let utility = chain.utility().get(&address).cloned().unwrap_or_default();
        let (first, capacity) = self.net.key_span(name).unwrap_or((0, 0));
        let ends = first + u64::from(capacity);
        let key = Obj::new()
            .num("first_slot", first)
            .num("capacity", u64::from(capacity))
            .num("ends", ends)
            .num("left", ends.saturating_sub(now))
            .finish();
        let pending = chain
            .votekeys
            .pending(now)
            .into_iter()
            .find(|(who, _)| *who == address)
            .map(|(_, first_slot)| first_slot);
        let account = self.account_json(chain, name, address, "validator");
        let account = match pending {
            Some(slot) => account.num("next_key_slot", slot),
            None => account,
        };
        let seat = chain.seats.get(address);
        let status = match seat {
            None => "left",
            Some(seat) if seat.leaves_at.is_some() => "leaving",
            Some(_) => "seated",
        };
        let account = account
            .str("status", status)
            .big("bond", seat.map_or(0, |seat| seat.bond));
        let account = match seat.and_then(|seat| seat.leaves_at) {
            Some(slot) => account.num("leaves_at", slot),
            None => account,
        };
        let account = match chain.seats.release_at(address) {
            Some(slot) => account.num("release_at", slot),
            None => account,
        };
        account
            .flag("flaky", self.net.is_flaky(name))
            .flag("active", chain.validators(now).contains(&address))
            .flag("rotating", self.net.rotation_pending(name))
            .num("votes", utility.votes)
            .num("proposals", utility.proposals)
            .num("txs_served", utility.txs_served)
            .num("missed_votes", utility.missed_votes)
            .num("missed_turns", utility.missed_turns)
            .num("points", utility.points)
            .big("earned", utility.earned)
            .big("earned_fees", utility.earned_fees)
            .raw("key", &key)
            .finish()
    }

    /// The validator set: how many seats, what one costs, and when the next change can
    /// happen (only at an epoch start).
    fn seats_json(&self, chain: &Chain, now: u64) -> String {
        let waiting = array(self.net.applicants().iter().map(|(name, address, first)| {
            Obj::new()
                .str("name", name)
                .str("address", &address.to_string())
                .num("first_slot", *first)
                .finish()
        }));
        Obj::new()
            .big("bond", chain.params().seat_bond)
            .num("held", chain.seats.len() as u64)
            .num("staying", chain.seats.staying() as u64)
            .num("min", MIN_SEATS as u64)
            .num("max", MAX_SEATS as u64)
            .num("unbond_epochs", chain.seats.unbond_epochs())
            .num("slot_seconds", SLOT_SECONDS)
            .num("voting", chain.seats.voting_at(now) as u64)
            .big("bonded", chain.seats.bonded())
            .num("next_change", next_epoch_start(now))
            .raw("waiting", &waiting)
            .finish()
    }

    /// What is coming up, each with the epoch it lands in.
    fn upcoming_json(&self, chain: &Chain, now: u64) -> String {
        // (slot, what, who)
        let mut events: Vec<(u64, &str, String)> = Vec::new();
        let next = next_epoch_start(now);
        events.push((
            next,
            "a new epoch begins",
            format!("epoch {}", epoch_of(next)),
        ));
        if let Some(at) = chain.upgrades().open().and_then(|p| p.activates_at) {
            if at > now {
                events.push((at, "a new runtime takes over", "the chain".to_string()));
            }
        }
        for (address, first_slot) in chain.votekeys.pending(now) {
            events.push((
                first_slot,
                "a new vote key goes live",
                self.web.who(address),
            ));
        }
        for (address, seat) in chain.seats.iter() {
            if let Some(slot) = seat.leaves_at.filter(|slot| *slot > now) {
                events.push((slot, "a seat closes", self.web.who(address)));
            }
        }
        for (name, _, first_slot) in self.net.applicants() {
            events.push((first_slot, "a seat opens", name));
        }
        for (name, _) in self.net.accounts() {
            if let Some((first, capacity)) = self.net.key_span(&name) {
                let ends = first + u64::from(capacity);
                if ends > now {
                    events.push((ends, "a vote key runs out", name));
                }
            }
        }
        events.sort_by_key(|event| event.0);
        array(events.into_iter().take(UPCOMING).map(|(slot, what, who)| {
            Obj::new()
                .num("slot", slot)
                .num("in", slot - now)
                .num("epoch", epoch_of(slot))
                .str("what", what)
                .str("who", &who)
                .finish()
        }))
    }
}

/// Where the chain is in its current epoch, for the epoch bar.
fn epoch_json(now: u64) -> String {
    let next = next_epoch_start(now);
    Obj::new()
        .num("slot", now)
        .num("number", epoch_of(now))
        .num("age", epoch_age(now))
        .num("length", SLOTS_PER_EPOCH)
        .num("next_start", next)
        .num("until_next", next - now)
        .finish()
}

/// The chain's rules, so the page can explain them without hard-coding numbers.
fn params_json(chain: &Chain, now: u64) -> String {
    let validators = chain.validators(now).len();
    let rules = chain.params();
    Obj::new()
        .big("reward_per_seat", rules.reward_per_seat_at(now))
        .big("reward_per_slot", rules.reward_pool(now, validators))
        .num("halving_slots", rules.halving_slots)
        .num("slots_per_year", SLOTS_PER_YEAR)
        .num("points_vote", POINTS_VOTE)
        .num("points_propose", POINTS_PROPOSE)
        .num("points_per_tx", POINTS_PER_TX)
        .num("max_txs_per_block", MAX_TXS_PER_BLOCK as u64)
        .num("quorum", Chain::quorum(validators) as u64)
        .num("min_activation_delay", MIN_ACTIVATION_DELAY)
        .num("max_wallets", MAX_WALLETS as u64)
        .big("fee_base", FEE_BASE)
        .big("fee_per_gas", FEE_PER_GAS)
        .big("fee_per_deploy_byte", FEE_PER_DEPLOY_BYTE)
        .flag("faucet", rules.network.has_faucet())
        .big("faucet_amount", FAUCET_AMOUNT)
        .num("faucet_cooldown", FAUCET_COOLDOWN_SLOTS)
        .finish()
}

/// Who a request counts as, for per-visitor limits: an IPv4 address, or an
/// IPv6 /64 (one home or server gets a whole /64, so counting single IPv6
/// addresses would let one visitor count as billions; QW-17).
pub(super) fn visitor(ip: std::net::IpAddr) -> std::net::IpAddr {
    use std::net::{IpAddr, Ipv6Addr};
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
    }
}

#[cfg(test)]
mod visitor_tests {
    use super::visitor;

    #[test]
    fn qw17_an_ipv6_slash_64_counts_as_one_visitor() {
        let a: std::net::IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let b: std::net::IpAddr = "2001:db8:1:2:bbbb::9".parse().unwrap();
        let c: std::net::IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(visitor(a), visitor(b));
        assert_ne!(visitor(a), visitor(c));
        let mapped: std::net::IpAddr = "::ffff:192.0.2.7".parse().unwrap();
        assert_eq!(
            visitor(mapped),
            "192.0.2.7".parse::<std::net::IpAddr>().unwrap()
        );
    }
}
