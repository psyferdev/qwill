//! The log: how `qwill devnet` shows what the chain did.
//!
//! One slot is one line you can read at a glance, with a few indented lines
//! under it for the interesting parts:
//!
//! ```text
//! slot    0  EPOCH  epoch 1 begins
//! slot    7  FINAL  alice proposed  votes 4/4  txs 2  gas 2,310
//!             alice sent 12 MTK to bob
//!             bob sent 25 QWL to carol
//!             pay  alice +1.6 · bob +0.8 · carol +0.8 · dave +0.8
//! slot    9  SKIP   dave was due to propose: the leader stayed silent
//! slot   20  KEY    alice announced a new vote key (live from slot 28)
//! ```
//!
//! Dev notes:
//! - **Plain text first.** Every line starts with `slot N  TAG`, so
//!   `qwill devnet | grep KEY` or `| grep SKIP` just works. Colour is added
//!   only when stdout is a terminal and `NO_COLOR` is unset, so piped output
//!   and files stay free of escape codes.
//! - **This file only formats.** It reads the chain's reports (see
//!   `qwill-chain/src/report.rs`) and returns strings; it never touches the
//!   chain and never prints. `devnet.rs` decides when to print.
//! - **Names, not addresses.** `Log::name` teaches it that an address is
//!   "alice"; anything unknown is shown as a short `0x1234…abcd`.

use qwill_chain::{
    epoch_of, is_epoch_start, Config, Finalized, Network, Params, SlotReport, SlotResult, TxKind,
    TxOutcome, TxReport, COIN_DECIMALS, COIN_NAME, COIN_SYMBOL, COIN_UNIT, FEE_BASE, FEE_PER_GAS,
    FLAKY_EVERY, POINTS_PER_TX, POINTS_PROPOSE, POINTS_VOTE,
};
use qwill_contracts::{Address, Event};
use std::collections::BTreeMap;
use std::io::IsTerminal;

// ── Settings ────────────────────────────────────────────────────────────
/// Indent of the lines under a slot line: lines up with the text after the tag.
const INDENT: &str = "            ";
/// Longest name (`alice`, `heidi`...), so the tables line up.
const NAME_WIDTH: usize = 9;

// ── Colour ──────────────────────────────────────────────────────────────
const GREEN: &str = "32";
const YELLOW: &str = "33";
const RED: &str = "31";
const CYAN: &str = "36";
const DIM: &str = "2";
const BOLD: &str = "1";

/// Whether to wrap text in colour codes.
#[derive(Clone, Copy)]
pub struct Style {
    color: bool,
}

impl Style {
    /// No colour, ever. For text that goes to the web page.
    pub fn plain() -> Self {
        Self { color: false }
    }

    /// Colour only on a real terminal, and never if `NO_COLOR` is set
    /// (<https://no-color.org>).
    pub fn detect() -> Self {
        Self {
            color: std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
        }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
}

// ── The log ─────────────────────────────────────────────────────────────
pub struct Log {
    style: Style,
    quiet: bool,
    names: BTreeMap<Address, String>,
    /// The network being shown: its bond and reward appear in the log.
    params: Params,
}

/// One validator's line in the end-of-run table.
pub struct Row {
    pub name: String,
    pub votes: u64,
    pub proposals: u64,
    pub missed: u64,
    pub points: u64,
    pub earned: u128,
    /// Earned from fees (smallest units).
    pub fees: u128,
}

impl Log {
    /// `quiet` keeps the slot lines, key changes and skips, and drops the
    /// per-transaction and per-reward lines.
    pub fn new(style: Style, quiet: bool) -> Self {
        Self {
            style,
            quiet,
            names: BTreeMap::new(),
            params: Network::Testnet.params(),
        }
    }

    /// Shows the bond and reward of `network` (the testnet's by default).
    pub fn for_network(mut self, network: Network) -> Self {
        self.params = network.params();
        self
    }

    /// From now on, `address` is shown as `name`.
    pub fn name(&mut self, address: Address, name: &str) {
        self.names.insert(address, name.to_string());
    }

    // ── What is printed once at the start ───────────────────────────────
    pub fn banner(&self, config: &Config, accounts: &[(String, Address)]) -> String {
        let mut out = vec![
            self.style.paint(
                BOLD,
                &format!(
                    "qwill devnet: {} validators on the {}, vote keys last {} slots each",
                    config.validators,
                    match config.network {
                        Network::Testnet => "testnet",
                        Network::Mainnet => "mainnet REHEARSAL (public keys, not a live chain)",
                    },
                    1u64 << config.key_height
                ),
            ),
            String::new(),
        ];
        for (index, (name, address)) in accounts.iter().enumerate() {
            let flaky = config.flaky && index + 1 == accounts.len();
            let note = if flaky {
                format!("  flaky: silent in one slot out of {FLAKY_EVERY}, so it earns less")
            } else {
                String::new()
            };
            out.push(format!(
                "  {name:<NAME_WIDTH$}{}{}",
                self.style.paint(DIM, &short(*address)),
                self.style.paint(YELLOW, &note)
            ));
        }
        out.push(String::new());
        let per_seat = self.params.reward_per_seat_at(0);
        out.push(format!(
            "  every slot creates {} {COIN_SYMBOL} ({COIN_NAME}), {} for each of the {} seats, shared by points: \
             vote {POINTS_VOTE}, propose {POINTS_PROPOSE}, +{POINTS_PER_TX} per transaction carried.",
            show_coins(self.params.reward_pool(0, config.validators)),
            show_coins(per_seat),
            config.validators
        ));
        if self.params.halving_slots > 0 {
            out.push(format!(
                "  That halves every {} slots (2 years).",
                grouped(self.params.halving_slots.into())
            ));
        }
        out.push(format!(
            "  Every transaction pays {} {COIN_SYMBOL} ({COIN_NAME}) plus {} per 10,000 gas; \
             the validators share it by the same points.",
            show_coins(FEE_BASE),
            show_coins(10_000 * FEE_PER_GAS)
        ));
        out.push("  A validator that is not there earns nothing.".to_string());
        out.push(String::new());
        out.join("\n")
    }

    // ── One slot ────────────────────────────────────────────────────────
    pub fn slot(&self, report: &SlotReport) -> String {
        let mut lines = Vec::new();

        if is_epoch_start(report.slot) {
            lines.push(self.epoch_line(report.slot));
        }

        for who in &report.activated {
            lines.push(self.key_line(
                report.slot,
                CYAN,
                &format!("{}'s new vote key is now live", self.who(*who)),
            ));
        }

        match &report.result {
            SlotResult::Finalized(done) => self.finalized(report, done, &mut lines),
            SlotResult::Skipped { leader, reason } => {
                let who = leader.map_or("nobody".to_string(), |leader| {
                    format!("{} was due to propose", self.who(leader))
                });
                lines.push(format!(
                    "{}  {}  {who}: {reason}",
                    self.slot_label(report.slot),
                    self.style.paint(YELLOW, "SKIP  "),
                ));
            }
        }
        lines.join("\n")
    }

    fn finalized(&self, report: &SlotReport, done: &Finalized, lines: &mut Vec<String>) {
        let mut line = format!(
            "{}  {}  {} proposed  votes {}/{}  txs {}  gas {}",
            self.slot_label(report.slot),
            self.style.paint(GREEN, "FINAL "),
            self.who(done.proposer),
            done.voters.len(),
            report.validators,
            done.txs.len(),
            grouped(done.gas_used.into()),
        );
        if done.fees > 0 {
            line.push_str(&format!("  fees {}", show_coins(done.fees)));
        }
        if !done.absent.is_empty() {
            let names: Vec<String> = done.absent.iter().map(|who| self.who(*who)).collect();
            line.push_str(
                &self
                    .style
                    .paint(YELLOW, &format!("  absent: {}", names.join(", "))),
            );
        }
        if done.bad_votes > 0 {
            line.push_str(
                &self
                    .style
                    .paint(RED, &format!("  bad votes: {}", done.bad_votes)),
            );
        }
        lines.push(line);

        // Key changes always show; they are rare and important.
        for tx in &done.txs {
            if let Some(text) = self.key_note(tx) {
                lines.push(self.key_line(report.slot, text.0, &text.1));
            }
        }
        for bond in &done.released {
            lines.push(self.key_line(
                report.slot,
                CYAN,
                &format!(
                    "{} left the validator set, bond of {} {COIN_SYMBOL} returned",
                    self.who(bond.who),
                    show_coins(bond.amount)
                ),
            ));
        }
        if self.quiet {
            return;
        }
        for tx in &done.txs {
            if let Some(text) = self.describe(tx) {
                lines.push(format!("{INDENT}{text}"));
            }
        }
        let pay: Vec<String> = done
            .rewards
            .iter()
            .map(|reward| {
                let fees = if reward.fees > 0 {
                    format!(" +{} {COIN_SYMBOL}", show_coins(reward.fees))
                } else {
                    String::new()
                };
                format!(
                    "{} +{}{fees}",
                    self.who(reward.who),
                    show_coins(reward.amount)
                )
            })
            .collect();
        lines.push(format!(
            "{INDENT}{}",
            self.style.paint(
                DIM,
                &match done.paid_slot {
                    Some(paid) => format!("pay for slot {paid}  {}", pay.join(" · ")),
                    None => "pay  nothing yet: a slot is paid by the next block".to_string(),
                }
            )
        ));
    }

    /// Lines for vote keys and seats (announcements and leave requests),
    /// shown at the top level as `KEY`. They are rare, so they always show.
    fn key_note(&self, tx: &TxReport) -> Option<(&'static str, String)> {
        if let TxOutcome::Slashed {
            offender,
            taken,
            paid,
            correlated,
            leaves_at,
            ..
        } = &tx.outcome
        {
            let mut line = format!(
                "{} was SLASHED for double voting: lost {} {COIN_SYMBOL} of its bond ({} to the proposer, the rest burned); it stops voting at slot {leaves_at}",
                self.who(*offender),
                show_coins(*taken),
                show_coins(*paid),
            );
            if !correlated.is_empty() {
                line.push_str(&format!(
                    "; more than a third of the seats were caught together, so {} lost the rest of their bonds",
                    correlated
                        .iter()
                        .map(|(who, _)| self.who(*who))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            return Some((RED, line));
        }
        if let (TxKind::Evidence { offender, .. }, TxOutcome::Rejected { reason }) =
            (&tx.kind, &tx.outcome)
        {
            return Some((
                RED,
                format!(
                    "evidence against {} was refused: {reason}",
                    self.who(*offender)
                ),
            ));
        }
        if !matches!(tx.kind, TxKind::Announce | TxKind::Leave) {
            return None;
        }
        let who = tx.sender.map_or("someone".to_string(), |a| self.who(a));
        Some(match &tx.outcome {
            TxOutcome::Announced {
                first_slot,
                joined: true,
            } => (
                CYAN,
                format!(
                    "{who} took a seat (bond {} {COIN_SYMBOL}), voting from slot {first_slot}",
                    show_coins(self.params.seat_bond)
                ),
            ),
            TxOutcome::Leaving { leaves_at } => (
                CYAN,
                format!(
                    "{who} will leave the validator set at the start of the next epoch, slot {leaves_at}"
                ),
            ),
            TxOutcome::Failed { reason, .. } => (RED, format!("{who}'s leave failed: {reason}")),
            TxOutcome::Announced { first_slot, .. } => (
                CYAN,
                format!("{who} announced a new vote key (live from slot {first_slot})"),
            ),
            TxOutcome::Rejected { reason } => (
                RED,
                format!("{who}'s key announcement was refused: {reason}"),
            ),
            _ => return None,
        })
    }

    /// One indented line for a transaction. `None` for announcements (they
    /// are `KEY` lines).
    fn describe(&self, tx: &TxReport) -> Option<String> {
        let sender = tx.sender.map_or("someone".to_string(), |a| self.who(a));
        let line = match (&tx.kind, &tx.outcome) {
            (TxKind::Announce | TxKind::Leave | TxKind::Evidence { .. }, _) => return None,
            (TxKind::Transfer { coin, to, amount }, TxOutcome::Moved) => {
                let shown = format!("{} {}", show_coins(*amount), coin.symbol());
                format!("{sender} sent {shown} to {}", self.who(*to))
            }
            (
                TxKind::Call { .. },
                TxOutcome::Ok {
                    gas_used, events, ..
                },
            ) => self.describe_events(&sender, events, *gas_used),
            (
                TxKind::Deploy { bytes },
                TxOutcome::Deployed {
                    contract, gas_used, ..
                },
            ) => format!(
                "{sender} deployed a contract of {} bytes at {} ({} gas)",
                grouped(*bytes as u128),
                self.who(*contract),
                grouped((*gas_used).into())
            ),
            (kind, TxOutcome::Failed { reason, .. }) => self.style.paint(
                RED,
                &format!("{sender}'s {} failed: {reason}", self.kind_name(kind)),
            ),
            (kind, TxOutcome::Rejected { reason }) => self.style.paint(
                RED,
                &format!("{sender}'s {} was refused: {reason}", self.kind_name(kind)),
            ),
            _ => return None,
        };
        Some(line)
    }

    fn describe_events(&self, sender: &str, events: &[Event], gas: u64) -> String {
        match events.len() {
            0 => format!("{sender} called a contract ({} gas)", grouped(gas.into())),
            1 => format!(
                "{sender} called a contract (1 event, {} gas)",
                grouped(gas.into())
            ),
            n => format!(
                "{sender} called a contract ({n} events, {} gas)",
                grouped(gas.into())
            ),
        }
    }

    fn kind_name(&self, kind: &TxKind) -> String {
        match kind {
            TxKind::Transfer { .. } => "transfer".to_string(),
            TxKind::Call { contract, .. } => format!("call to {}", self.who(*contract)),
            TxKind::Announce => "key announcement".to_string(),
            TxKind::Leave => "leave request".to_string(),
            TxKind::Deploy { bytes } => format!("deploy of {bytes} bytes"),
            TxKind::ProposeRuntime { bytes, .. } => format!("runtime proposal ({bytes} bytes)"),
            TxKind::ApproveRuntime { .. } => "runtime approval".to_string(),
            TxKind::Evidence { offender, .. } => {
                format!("evidence against {}", self.who(*offender))
            }
        }
    }

    /// One line when an epoch begins: the chain's slow clock, when seats
    /// change and upgrades land.
    fn epoch_line(&self, slot: u64) -> String {
        format!(
            "{}  {}  epoch {} begins",
            self.slot_label(slot),
            self.style.paint(DIM, "EPOCH "),
            epoch_of(slot)
        )
    }

    /// One transaction in plain words: whether it worked, and what happened.
    pub fn tx_text(&self, tx: &TxReport) -> (bool, String) {
        let worked = !matches!(
            tx.outcome,
            TxOutcome::Failed { .. } | TxOutcome::Rejected { .. }
        );
        let text = self
            .key_note(tx)
            .map(|(_, text)| text)
            .or_else(|| self.describe(tx))
            .unwrap_or_else(|| "a transaction".to_string());
        (worked, text)
    }

    fn key_line(&self, slot: u64, color: &str, text: &str) -> String {
        format!(
            "{}  {}  {}",
            self.slot_label(slot),
            self.style.paint(color, "KEY   "),
            text
        )
    }

    fn slot_label(&self, slot: u64) -> String {
        format!("slot {slot:>5}")
    }

    /// A name if we know one, otherwise a short hex form.
    /// The name an address goes by here, or a short `0x1234…abcd`.
    /// The name an address was given, if it was given one.
    pub fn name_of(&self, address: Address) -> Option<String> {
        self.names.get(&address).cloned()
    }

    pub fn who(&self, address: Address) -> String {
        if address.is_zero() {
            return "nobody".to_string();
        }
        self.names
            .get(&address)
            .cloned()
            .unwrap_or_else(|| short(address))
    }

    // ── What is printed once at the end ─────────────────────────────────
    /// A table of who did what and what they earned.
    pub fn summary(
        &self,
        played: u64,
        finalized: u64,
        created: u128,
        bonded: u128,
        rows: &[Row],
    ) -> String {
        let mut out = vec![
            String::new(),
            self.style.paint(
                BOLD,
                &format!(
                    "{played} slots played: {finalized} final, {} skipped. {} {COIN_SYMBOL} created. \
                     {} {COIN_SYMBOL} is bonded in seats.",
                    played - finalized,
                    show_coins(created),
                    show_coins(bonded)
                ),
            ),
            String::new(),
        ];

        let headers = [
            "validator",
            "votes",
            "proposed",
            "missed",
            "points",
            "earned",
            "share",
            COIN_SYMBOL,
        ];
        let body: Vec<Vec<String>> = rows
            .iter()
            .map(|row| {
                vec![
                    row.name.clone(),
                    row.votes.to_string(),
                    row.proposals.to_string(),
                    row.missed.to_string(),
                    row.points.to_string(),
                    show_coins(row.earned),
                    percent(row.earned, created),
                    show_coins(row.fees),
                ]
            })
            .collect();
        out.extend(self.table(&headers, &body));
        out.push(String::new());
        out.push(self.style.paint(
            DIM,
            "missed = slots where the validator should have voted and did not (or should have led).",
        ));
        out.join("\n")
    }

    /// Left-aligns the first column and right-aligns the rest.
    fn table(&self, headers: &[&str], rows: &[Vec<String>]) -> Vec<String> {
        let widths: Vec<usize> = (0..headers.len())
            .map(|column| {
                rows.iter()
                    .map(|row| row[column].chars().count())
                    .chain([headers[column].chars().count()])
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let format_row = |cells: Vec<&str>| {
            let mut line = String::from("  ");
            for (column, cell) in cells.iter().enumerate() {
                let width = widths[column];
                if column == 0 {
                    line.push_str(&format!("{cell:<width$}"));
                } else {
                    line.push_str(&format!("  {cell:>width$}"));
                }
            }
            line
        };

        let mut lines = vec![self.style.paint(DIM, &format_row(headers.to_vec()))];
        lines.extend(
            rows.iter()
                .map(|row| format_row(row.iter().map(String::as_str).collect())),
        );
        lines
    }
}

// ── Number and address formatting ───────────────────────────────────────
/// `1234567` becomes `1,234,567`.
pub fn grouped(number: u128) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Amounts have `COIN_DECIMALS` (6) decimals: `1_500_000` is `1.5`, `1_000` is
/// `0.001`.
pub fn show_coins(amount: u128) -> String {
    let whole = grouped(amount / COIN_UNIT);
    let fraction = format!(
        "{:0width$}",
        amount % COIN_UNIT,
        width = COIN_DECIMALS as usize
    );
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        whole
    } else {
        format!("{whole}.{fraction}")
    }
}

/// `part` of `total` as a percentage with one decimal.
fn percent(part: u128, total: u128) -> String {
    if total == 0 {
        return "-".to_string();
    }
    let tenths = part * 1000 / total;
    format!("{}.{}%", tenths / 10, tenths % 10)
}

/// `0x1234…abcd`: enough to tell addresses apart.
fn short(address: Address) -> String {
    let bytes = &address.0;
    let last = bytes.len() - 1;
    format!(
        "0x{:02x}{:02x}…{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[last - 1],
        bytes[last]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_get_separators() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }

    #[test]
    fn amounts_show_their_decimals() {
        assert_eq!(show_coins(0), "0");
        assert_eq!(show_coins(1_000), "0.001");
        assert_eq!(show_coins(1_500_000), "1.5");
        assert_eq!(show_coins(1), "0.000001");
        assert_eq!(show_coins(100_000_000 * COIN_UNIT), "100,000,000");
    }

    #[test]
    fn percentages_have_one_decimal() {
        assert_eq!(percent(1, 3), "33.3%");
        assert_eq!(percent(1, 1), "100.0%");
        assert_eq!(percent(0, 0), "-");
    }

    #[test]
    fn unknown_addresses_are_shortened_and_known_ones_named() {
        let mut log = Log::new(Style { color: false }, false);
        let alice = Address([7; 20]);
        assert_eq!(log.who(alice), "0x0707…0707");
        log.name(alice, "alice");
        assert_eq!(log.who(alice), "alice");
        assert_eq!(log.who(Address::ZERO), "nobody");
    }

    #[test]
    fn colour_is_only_added_when_asked() {
        assert_eq!(Style { color: false }.paint(GREEN, "x"), "x");
        assert_eq!(Style { color: true }.paint(GREEN, "x"), "\x1b[32mx\x1b[0m");
    }
}
