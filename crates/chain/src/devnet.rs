//! The devnet: a whole chain with its validators, running in one process.
//!
//! One call to `step` plays one slot: validators do their housekeeping (rotate
//! vote keys), a little demo traffic is created, the leader builds a block,
//! everyone votes, the chain finalizes it and pays out. The result is a
//! `SlotReport` that the log (or the front end) shows.
//!
//! Dev notes:
//! - **What is real:** every signature (identity and vote keys), every vote
//!   check, the contract execution, rotations, rewards. **What is simulated:**
//!   the network. All validators live in this process, so "sending a vote" is
//!   a function call. There is no gossip, latency or forking.
//! - **Devnet keys come from names.** `alice` always gets the same keys, so
//!   addresses stay the same between runs and logs are comparable. That also
//!   means these keys are public knowledge: never put value behind them.
//! - **The demo traffic** (small transfers around a ring) exists so a fresh
//!   chain has something to show.
//!   `Config::traffic` turns it off.
//! - **The last validator is flaky on purpose** (`Config::flaky`): it skips
//!   every third vote and turn, which makes the utility rewards visible.
//! - **Two networks, one process.** `Config::network` picks the rules
//!   (`network.rs`). The TESTNET gives every validator some coins for fees and
//!   funds a `faucet` wallet that hands out a little to anyone, once per
//!   cooldown. The MAINNET is a REHEARSAL: the real genesis rules (exactly
//!   100,000,000 QWL, the real bond and rewards), no faucet, and the
//!   allocation held by wallets whose keys come from their names, so anyone can
//!   spend them. It shows what mainnet will look like; it is not mainnet.
//! - **The chain's own wallets** (`faucet`, and on the rehearsal `community`,
//!   `treasury`, `ecosystem`) are visible but cannot be driven by hand
//!   (`Devnet::submit_as` refuses them); only the faucet's own rule spends
//!   from the faucet.

use crate::block::Block;
use crate::chain::{block_capacity, tx_gas, Chain};
use crate::codec::{Put, Reader};
use crate::error::{Error, Result};
use crate::fees;
use crate::genesis::{Allocation, Genesis};
use crate::hash::shake;
use crate::journal::Input;
use crate::ledger::Coin;
use crate::network::Network;
use crate::report::{SlotReport, SlotResult, TxKind, TxOutcome, TxReport};
use crate::settings::{
    COIN_UNIT, MAINNET_ALLOCATION, MAINNET_SUPPLY, MIN_ACTIVATION_DELAY, SLOTS_PER_EPOCH,
    UNBOND_EPOCHS,
};
use crate::slashing::Evidence;
use crate::tx::{Body, Tx};
use crate::validator::{Action, Behavior, Validator, ACTIVATION_SLACK, ROTATE_WHEN_LEFT};
use crate::wallet::Wallet;
use qwill_contracts::Address;
use std::collections::{BTreeMap, BTreeSet};

// ── Settings ────────────────────────────────────────────────────────────
/// Names given to validators, in order. Also the most you can run.
pub const NAMES: [&str; 10] = [
    "alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi", "ivan", "judy",
];
/// Gas limit the node gives the read-only contract questions it asks (see
/// `Contracts::dry_run`). Nothing is charged for it.
pub const DEMO_GAS: u64 = 200_000;
/// The unit of the demo traffic's ring: 0.01 QWL. Each slot one validator
/// passes one to nine of these to the next, so it is small beside the 1,000
/// QWL each testnet validator starts with.
const RING_UNIT: u128 = COIN_UNIT / 100;
/// A flaky validator is silent in every slot divisible by this.
pub const FLAKY_EVERY: u64 = 3;
/// Most wallets people can create. Each holds a key in memory.
pub const MAX_WALLETS: usize = 20;
/// Most transactions that may wait for a block. Beyond this, new ones are refused.
pub const MAX_MEMPOOL: usize = 500;
/// Longest wallet name.
const MAX_NAME_LEN: usize = 16;
/// What the testnet faucet hands out each tap: 300 QWL, enough for a seat's
/// bond (200) and about 100,000 plain transfers' worth of fees. The faucet is
/// one wallet with its own balance, so it can run dry; it never borrows from a
/// validator.
pub const FAUCET_AMOUNT: u128 = 300 * COIN_UNIT;
/// How long an address waits between taps, in slots (30 slots is 2 minutes at
/// the 4 s slot time). Per address, so making wallets gets round it, but a
/// devnet has at most `MAX_WALLETS` of them.
pub const FAUCET_COOLDOWN_SLOTS: u64 = 30;
/// How many taps the faucet is stocked for at genesis (`Config::faucet_taps`).
/// It is created with exactly that many taps' worth of coins (testnet coins
/// are play money, with no fixed total), plus `FAUCET_FEE_ALLOWANCE` per tap
/// to pay its own fees. When the stock
/// is gone the faucet says so (`Error::FaucetDry`) and stays dry: nothing
/// tops it up.
pub const FAUCET_TAPS: u64 = 1_000;
/// Per tap, set aside for the faucet's own fees: 1 QWL, far more than the
/// one transaction of a tap ever costs (0.001 QWL).
pub const FAUCET_FEE_ALLOWANCE: u128 = COIN_UNIT;
/// The faucet's wallet name. Reserved: nobody else can create it.
pub const FAUCET_NAME: &str = "faucet";
/// Each testnet validator starts with this much, so it can pay fees.
pub const TESTNET_VALIDATOR_COINS: u128 = 1_000 * COIN_UNIT;
/// Shortest vote key a devnet accepts: at least twice the rotation window.
pub const MIN_KEY_HEIGHT: u8 = 5;
/// Longest: making a key takes time proportional to its slots, and every
/// validator makes one at start and again at each rotation.
pub const MAX_KEY_HEIGHT: u8 = 10;

const _: () = assert!((1u64 << MIN_KEY_HEIGHT) >= 2 * ROTATE_WHEN_LEFT);

#[derive(Debug, Clone)]
pub struct Config {
    /// How many validators (4 to 10 is sensible; fewer than 4 cannot tolerate
    /// a silent one).
    pub validators: usize,
    /// Each vote key lasts `2^key_height` slots. Small on purpose, so rotation
    /// happens within a short run.
    pub key_height: u8,
    /// Make the last validator flaky.
    pub flaky: bool,
    /// Create demo transactions.
    pub traffic: bool,
    /// Epochs a bond stays locked after its seat stops voting. The real value
    /// is 3 days (`UNBOND_EPOCHS`); use a small one to watch a leave finish.
    pub unbond_epochs: u64,
    /// Which rules to run (see `network.rs`). `Mainnet` is a rehearsal.
    pub network: Network,
    /// How many taps the testnet faucet is stocked for (`FAUCET_TAPS`).
    pub faucet_taps: u64,
    /// Where the node's own keys (validators, the faucet, devnet wallets)
    /// come from. `None`: from their names, which anyone can repeat, so
    /// anyone could sign as `alice`. Fine on your own computer; a public node
    /// MUST set a secret (see `qwill devnet --public`). Not written to the
    /// journal: `keys=secret` there only says that one is needed.
    pub secret: Option<[u8; 32]>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            validators: 4,
            key_height: 5,
            flaky: true,
            traffic: true,
            unbond_epochs: UNBOND_EPOCHS,
            network: Network::Testnet,
            faucet_taps: FAUCET_TAPS,
            secret: None,
        }
    }
}

pub struct Devnet {
    chain: Chain,
    validators: Vec<Validator>,
    wallets: Vec<Wallet>,
    mempool: Vec<Tx>,
    traffic: bool,
    /// How many validators the chain started with. The demo traffic uses only
    /// these, so seats that come and go do not disturb it.
    founders: usize,
    key_height: u8,
    /// Accounts that have applied for a seat and are waiting for the chain to
    /// say yes. They become validators when it does.
    applicants: Vec<Validator>,
    /// Names of the chain's own wallets (see the dev notes).
    system: BTreeSet<String>,
    /// The slot each address last tapped the faucet.
    taps: BTreeMap<Address, u64>,
    /// What happened from outside since the owner last asked (`take_inputs`):
    /// what a node writes to its journal (see `journal.rs`).
    inputs: Vec<Input>,
    /// While replaying a journal: who voted in the slot being replayed.
    trusted_voters: Option<Vec<u8>>,
    /// Replaying: the clock reading the journal recorded for this slot.
    replay_now_ms: Option<u64>,
    /// Replaying: transactions the node signed the first time, waiting to be
    /// used in place of signing again (`Input::Signed`).
    tape: std::collections::VecDeque<Tx>,
    /// Replaying: a recorded transaction did not match what the node made.
    tape_broken: bool,
    /// See `Config::secret`.
    secret: Option<[u8; 32]>,
}

const WALLET_DOMAIN: &str = "qwill/devnet/wallet/v0";

/// The first bytes of a saved devnet (`Devnet::save`).
const DEVNET_MAGIC: &[u8; 14] = b"qwill-devnet/2";

/// The seed of a key the devnet holds: from its name alone, or from a secret
/// and its name (see `Config::secret`).
fn key_seed(secret: Option<&[u8; 32]>, domain: &str, name: &str) -> [u8; 32] {
    match secret {
        Some(secret) => shake::<32>(domain, &[secret, name.as_bytes()]),
        None => shake::<32>(domain, &[name.as_bytes()]),
    }
}

impl Devnet {
    pub fn new(config: &Config) -> Result<Self> {
        if !(1..=NAMES.len()).contains(&config.validators) {
            return Err(Error::Malformed("validator count (1 to 10)"));
        }
        // A key must outlast the rotation window twice over, or a validator
        // could run dry before its replacement goes live.
        if !(MIN_KEY_HEIGHT..=MAX_KEY_HEIGHT).contains(&config.key_height) {
            return Err(Error::Malformed("key height (5 to 10)"));
        }

        let mut validators = Vec::new();
        let mut genesis = Vec::new();
        for (index, name) in NAMES.iter().take(config.validators).enumerate() {
            let behavior =
                if config.flaky && config.validators > 1 && index + 1 == config.validators {
                    Behavior::Flaky { every: FLAKY_EVERY }
                } else {
                    Behavior::Steady
                };
            let seed = key_seed(config.secret.as_ref(), "qwill/devnet/v0", name);
            let (validator, announcement) =
                Validator::new(name, &seed, config.key_height, behavior, config.network)?;
            validators.push(validator);
            genesis.push(announcement);
        }

        let network = config.network;
        let mut start = Genesis::new(network);
        start.founders = genesis;
        let mut system = BTreeSet::new();
        let mut wallets = Vec::new();
        let addresses: Vec<Address> = validators.iter().map(|v| v.address).collect();
        let secret = config.secret;
        let mut chain_wallet = |name: &str| -> Result<Address> {
            let seed = key_seed(secret.as_ref(), WALLET_DOMAIN, name);
            let wallet = Wallet::devnet(name, &seed)?;
            let address = wallet.address;
            system.insert(name.to_string());
            wallets.push(wallet);
            Ok(address)
        };
        let mut give = |label: &str, coin: Coin, who: Address, amount: u128| {
            start.allocations.push(Allocation {
                label: label.to_string(),
                coin,
                who,
                amount,
            });
        };
        match network {
            Network::Testnet => {
                for who in &addresses {
                    give("validator", Coin::Native, *who, TESTNET_VALIDATOR_COINS);
                }
                let faucet = chain_wallet(FAUCET_NAME)?;
                let taps = u128::from(config.faucet_taps);
                give(
                    FAUCET_NAME,
                    Coin::Native,
                    faucet,
                    taps * (FAUCET_AMOUNT + FAUCET_FEE_ALLOWANCE),
                );
            }
            Network::Mainnet => {
                for (label, percent) in MAINNET_ALLOCATION {
                    let total = MAINNET_SUPPLY / 100 * percent;
                    if label == "founders" {
                        // Split evenly among the founders; any rounding
                        // left over goes to the first.
                        let each = total / addresses.len() as u128;
                        let rest = total - each * addresses.len() as u128;
                        for (index, who) in addresses.iter().enumerate() {
                            let extra = if index == 0 { rest } else { 0 };
                            give(label, Coin::Native, *who, each + extra);
                        }
                    } else {
                        let who = chain_wallet(label)?;
                        give(label, Coin::Native, who, total);
                    }
                }
            }
        }
        let mut chain = Chain::from_genesis(&start)?;
        chain.seats.set_unbond_epochs(config.unbond_epochs);
        Ok(Self {
            chain,
            validators,
            wallets,
            mempool: Vec::new(),
            traffic: config.traffic,
            founders: config.validators,
            key_height: config.key_height,
            applicants: Vec::new(),
            system,
            taps: BTreeMap::new(),
            inputs: Vec::new(),
            trusted_voters: None,
            replay_now_ms: None,
            tape: std::collections::VecDeque::new(),
            tape_broken: false,
            secret: config.secret,
        })
    }

    // ── Saving and resuming ─────────────────────────────────────────────
    /// Everything this devnet holds, to start again from here instead of
    /// from genesis (`resume`): the chain's snapshot, its validators (with
    /// their seeds: this holds secrets, keep it with the journal), wallets,
    /// faucet cooldowns and the waiting transactions. Take it between slots,
    /// once `take_inputs` has handed everything to the journal.
    pub fn save(&self) -> Vec<u8> {
        let mut put = Put::new().raw(DEVNET_MAGIC).bytes(&self.chain.snapshot());
        for list in [&self.validators, &self.applicants] {
            put = put.u32(list.len() as u32);
            for validator in list.iter() {
                put = validator.save(put);
            }
        }
        let theirs: Vec<&Wallet> = self
            .wallets
            .iter()
            .filter(|w| !self.system.contains(&w.name))
            .collect();
        put = put.u32(theirs.len() as u32);
        for wallet in theirs {
            put = put.bytes(wallet.name.as_bytes());
        }
        put = put.u64(self.taps.len() as u64);
        for (who, slot) in &self.taps {
            put = put.address(*who).u64(*slot);
        }
        put = put.u32(self.mempool.len() as u32);
        for tx in &self.mempool {
            put = put.bytes(&tx.encode());
        }
        put.finish()
    }

    /// Starts a devnet from what `save` wrote, with `config` (the one it was
    /// made with: its genesis must be the saved chain's). The chain is
    /// rebuilt from its snapshot and checked against its state root.
    pub fn resume(config: &Config, bytes: &[u8]) -> Result<Self> {
        let mut net = Self::new(config)?;
        let mut reader = Reader::new(bytes);
        if &reader.take_array::<14>("saved devnet")? != DEVNET_MAGIC {
            return Err(Error::BadSnapshot("not a saved devnet".into()));
        }
        let chain = Chain::from_snapshot(&reader.bytes("chain snapshot")?)?;
        if chain.chain_id() != net.chain.chain_id() {
            return Err(Error::BadSnapshot(
                "it was saved from a chain with another genesis".into(),
            ));
        }
        let slot = chain.next_slot();
        let mut lists = [Vec::new(), Vec::new()];
        for list in &mut lists {
            for _ in 0..reader.u32("number of validators")? {
                list.push(Validator::restore(&mut reader, slot)?);
            }
        }
        let [validators, applicants] = lists;
        for _ in 0..reader.u32("number of wallets")? {
            let name = String::from_utf8(reader.bytes("wallet name")?)
                .map_err(|_| Error::Malformed("wallet name"))?;
            let seed = key_seed(net.secret.as_ref(), WALLET_DOMAIN, &name);
            net.wallets.push(Wallet::devnet(&name, &seed)?);
        }
        for _ in 0..reader.u64("number of faucet taps")? {
            let who = reader.address("faucet tap")?;
            net.taps.insert(who, reader.u64("tap slot")?);
        }
        for _ in 0..reader.u32("number of waiting transactions")? {
            net.mempool
                .push(Tx::decode(&reader.bytes("waiting transaction")?)?);
        }
        reader.finish("saved devnet (extra bytes at the end)")?;
        net.chain = chain;
        net.validators = validators;
        net.applicants = applicants;
        Ok(net)
    }

    // ── The journal ─────────────────────────────────────────────────────
    /// Everything that happened from outside since the last call, oldest
    /// first, for a node to append to its journal. Nothing is recorded for a
    /// call that failed, since it changed nothing.
    pub fn take_inputs(&mut self) -> Vec<Input> {
        std::mem::take(&mut self.inputs)
    }

    /// Plays one journal input again. A slot replays with the voters the
    /// journal names and no vote signatures (see `journal.rs` for why that is
    /// safe only for a node's own journal). Returns the slot's report for a
    /// `Step`. An error means the journal and the chain disagree: stop.
    pub fn replay(&mut self, input: &Input) -> Result<Option<SlotReport>> {
        let report = match input {
            Input::Step { voters, seen_ms } => {
                self.trusted_voters = Some(voters.clone());
                self.replay_now_ms = Some(*seen_ms);
                let report = self.step();
                self.trusted_voters = None;
                self.replay_now_ms = None;
                Some(report)
            }
            Input::Tx(bytes) => {
                self.submit_raw(Tx::decode(bytes)?)?;
                None
            }
            Input::Wallet(name) => {
                self.create_wallet(name)?;
                None
            }
            Input::Faucet(to) => {
                self.faucet(*to)?;
                None
            }
            Input::Join(name) => {
                self.join(name)?;
                None
            }
            Input::Rotate(name) => {
                self.rotate(name)?;
                None
            }
            Input::Signed(bytes) => {
                self.tape.push_back(Tx::decode(bytes)?);
                None
            }
        };
        if std::mem::take(&mut self.tape_broken) {
            self.tape.clear();
            return Err(Error::Malformed(
                "journal: a transaction the node signed does not match the replay",
            ));
        }
        // The journal already holds these.
        self.inputs.clear();
        Ok(report)
    }

    // ── Reading ─────────────────────────────────────────────────────────
    pub fn chain(&self) -> &Chain {
        &self.chain
    }

    /// Which rules this devnet runs.
    pub fn network(&self) -> Network {
        self.chain.network()
    }

    /// `(name, address)` for every validator, in the order they were made.
    pub fn accounts(&self) -> Vec<(String, Address)> {
        self.validators
            .iter()
            .map(|v| (v.name.clone(), v.address))
            .collect()
    }

    /// The vote key a validator is using: first slot and number of slots.
    pub fn key_span(&self, name: &str) -> Option<(u64, u32)> {
        self.validators
            .iter()
            .find(|v| v.name == name)
            .map(Validator::key_span)
    }

    /// Transactions waiting for a block.
    pub fn mempool_len(&self) -> usize {
        self.mempool.len()
    }

    /// The transactions waiting for a block, in the order they arrived.
    pub fn pending(&self) -> &[Tx] {
        &self.mempool
    }

    // ── Accounts people can use ─────────────────────────────────────────
    /// Makes a wallet: an account with no vote key, for sending and holding.
    /// Names are 1 to 16 letters, digits, `-` or `_`, and unique among all
    /// validators and wallets.
    pub fn create_wallet(&mut self, name: &str) -> Result<Address> {
        let name = name.to_ascii_lowercase();
        let usable = !name.is_empty()
            && name.len() <= MAX_NAME_LEN
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let theirs = self
            .wallets
            .iter()
            .filter(|w| !self.system.contains(&w.name))
            .count();
        if !usable || self.address_of(&name).is_some() || theirs >= MAX_WALLETS {
            return Err(Error::BadName(name));
        }
        let seed = key_seed(self.secret.as_ref(), WALLET_DOMAIN, &name);
        let wallet = Wallet::devnet(&name, &seed)?;
        let address = wallet.address;
        self.wallets.push(wallet);
        self.inputs.push(Input::Wallet(name));
        Ok(address)
    }

    /// `(name, address)` for every wallet, in the order they were made.
    pub fn wallets(&self) -> Vec<(String, Address)> {
        self.wallets
            .iter()
            .map(|w| (w.name.clone(), w.address))
            .collect()
    }

    /// The address of a validator or wallet by name.
    pub fn address_of(&self, name: &str) -> Option<Address> {
        let validators = self.validators.iter().map(|v| (&v.name, v.address));
        let wallets = self.wallets.iter().map(|w| (&w.name, w.address));
        validators
            .chain(wallets)
            .find(|(n, _)| n.as_str() == name)
            .map(|(_, address)| address)
    }

    /// Whether `name` is one of the chain's own wallets (the faucet, and the
    /// mainnet rehearsal's allocation wallets).
    pub fn is_system(&self, name: &str) -> bool {
        self.system.contains(name)
    }

    /// Hands `to` a little to start with: `FAUCET_AMOUNT`, sent by the faucet
    /// wallet as an ordinary transaction. Testnet only, and once per address per
    /// `FAUCET_COOLDOWN_SLOTS`. The faucet pays the fees itself.
    pub fn faucet(&mut self, to: Address) -> Result<()> {
        if !self.network().has_faucet() {
            return Err(Error::FaucetOff);
        }
        let slot = self.chain.next_slot();
        if let Some(last) = self.taps.get(&to) {
            let ready_at = last + FAUCET_COOLDOWN_SLOTS;
            if slot < ready_at {
                return Err(Error::FaucetCooldown { ready_at });
            }
        }
        let faucet = self.address_of(FAUCET_NAME).ok_or(Error::FaucetOff)?;
        let body = Body::Transfer {
            coin: Coin::Native,
            to,
            amount: FAUCET_AMOUNT,
        };
        if self.chain.ledger.balance(faucet) < FAUCET_AMOUNT + fees::cap(&body) {
            return Err(Error::FaucetDry);
        }
        self.submit_own(FAUCET_NAME, body)?;
        self.taps.insert(to, slot);
        self.inputs.push(Input::Faucet(to));
        Ok(())
    }

    /// The slot after which `to` may tap the faucet again, if it must wait.
    pub fn faucet_ready_at(&self, to: Address) -> Option<u64> {
        let ready_at = self.taps.get(&to)? + FAUCET_COOLDOWN_SLOTS;
        (self.chain.next_slot() < ready_at).then_some(ready_at)
    }

    // ── Sending transactions ────────────────────────────────────────────
    /// Signs `body` as the named validator or wallet (we hold all the devnet
    /// keys) and puts it in the waiting list. Returns the account's address.
    /// Refused for the chain's own wallets, and for a sender that cannot cover
    /// the most the transaction could cost.
    pub fn submit_as(&mut self, name: &str, body: Body) -> Result<Address> {
        if self.system.contains(name) {
            return Err(Error::Malformed("account name (it belongs to the chain)"));
        }
        let sender = self.submit_signed(name, body)?;
        // The exact bytes, so the transaction keeps its id after a replay.
        if let Some(tx) = self.mempool.last() {
            self.inputs.push(Input::Tx(tx.encode()));
        }
        Ok(sender)
    }

    /// Signs `body` as one of the node's own accounts and queues it, through
    /// the tape (see `own`): for the faucet and the demo traffic.
    fn submit_own(&mut self, name: &str, body: Body) -> Result<Address> {
        let (sender, tx) = self.sign_as(name, body)?;
        let tx = self.own(tx);
        self.mempool.push(tx);
        Ok(sender)
    }

    /// `submit_as` without the guard on the chain's own wallets.
    fn submit_signed(&mut self, name: &str, body: Body) -> Result<Address> {
        let (sender, tx) = self.sign_as(name, body)?;
        self.mempool.push(tx);
        Ok(sender)
    }

    /// Checks `name` can pay for `body`, and signs it.
    fn sign_as(&mut self, name: &str, body: Body) -> Result<(Address, Tx)> {
        if self.mempool.len() >= MAX_MEMPOOL {
            return Err(Error::MempoolFull(self.mempool.len()));
        }
        let chain = self.chain.chain_id();
        let nonce = self.next_nonce(name)?;
        let sender = self
            .address_of(name)
            .ok_or(Error::Malformed("account name"))?;
        // While the chain is quiet, the floor price and no tip (the form
        // every wallet can sign); when it is busy, up to twice the base fee,
        // so the transaction survives the fee rising for a few blocks.
        let base_fee = self.chain.base_fee();
        let caps = (base_fee > crate::settings::BASE_FEE_FLOOR).then_some(crate::tx::FeeCaps {
            max_fee_per_gas: base_fee * 2,
            tip_per_gas: 0,
        });
        let max_fee = caps.map_or(base_fee, |c| c.max_fee_per_gas);
        let need = if matches!(
            body,
            Body::ProposeRuntime { .. } | Body::ApproveRuntime { .. }
        ) {
            fees::cap(&body)
        } else {
            self.chain.fee_cap_at(&body, max_fee)?
        };
        let have = self.chain.ledger.balance_of(Coin::Native, sender);
        if have < need {
            return Err(Error::CannotPayFee { have, need });
        }
        let signed = if let Some(v) = self.validators.iter_mut().find(|v| v.name == name) {
            (v.address, v.sign_tx_with(chain, nonce, caps, body)?)
        } else if let Some(w) = self.wallets.iter_mut().find(|w| w.name == name) {
            (w.address, w.sign_tx_with(chain, nonce, caps, body)?)
        } else {
            return Err(Error::Malformed("account name"));
        };
        Ok((signed.0, Tx::Signed(signed.1)))
    }

    /// A transaction the node just signed itself. The node's keys sign
    /// deterministically (`Wallet::devnet`, `Validator`), so a replay makes
    /// the very same bytes and the id stays the same (QW-34): nothing needs
    /// recording. A journal written while these were recorded (`X` lines)
    /// still replays: the recorded bytes are used, once checked to say the
    /// same thing as `fresh`.
    fn own(&mut self, fresh: Tx) -> Tx {
        let Some(recorded) = self.tape.pop_front() else {
            return fresh;
        };
        if same_content(&recorded, &fresh) {
            recorded
        } else {
            self.tape_broken = true;
            fresh
        }
    }

    /// Queues a transaction that was signed somewhere else (a wallet on the
    /// user's own device). Everything is checked here, because nobody else
    /// has: the signature is valid *for this network*, the sender is not one
    /// of the chain's own wallets, the transaction number is the next one
    /// (counting what is already waiting), and the sender can cover the most
    /// it could cost. Returns the sender.
    pub fn submit_raw(&mut self, tx: Tx) -> Result<Address> {
        if let Tx::Evidence(evidence) = tx {
            return self.submit_evidence(evidence);
        }
        let Tx::Signed(signed) = tx else {
            // Rotation announcements come from validators' own nodes, not wallets.
            return Err(Error::Malformed(
                "transaction (only signed transfers and calls)",
            ));
        };
        if self.mempool.len() >= MAX_MEMPOOL {
            return Err(Error::MempoolFull(self.mempool.len()));
        }
        let sender = signed.sender(self.chain.chain_id())?;
        if self
            .system
            .iter()
            .any(|name| self.address_of(name) == Some(sender))
        {
            return Err(Error::Malformed("sender (it belongs to the chain)"));
        }
        let expected = self.next_nonce_of(sender);
        if signed.nonce != expected {
            return Err(Error::BadNonce {
                expected,
                got: signed.nonce,
            });
        }
        // The chain's own admission rules: a `Leave` needs a seat that can
        // leave, governance needs a live validator, everything else must be
        // able to pay. A refused transaction is never journaled.
        self.chain
            .precheck(self.chain.next_slot(), sender, &signed)?;
        let tx = Tx::Signed(signed);
        self.inputs.push(Input::Tx(tx.encode()));
        self.mempool.push(tx);
        Ok(sender)
    }

    /// Queues evidence of a double vote (`slashing.rs`), from anyone. It must
    /// slash someone: genuine votes, a seat not slashed yet, and no evidence
    /// against the same seat already waiting. Returns the offender.
    pub fn submit_evidence(&mut self, evidence: Evidence) -> Result<Address> {
        if self.mempool.len() >= MAX_MEMPOOL {
            return Err(Error::MempoolFull(self.mempool.len()));
        }
        let offender = evidence.offender();
        if self
            .mempool
            .iter()
            .any(|tx| matches!(tx, Tx::Evidence(e) if e.offender() == offender))
        {
            return Err(Error::AlreadySlashed(offender));
        }
        self.chain
            .check_evidence(self.chain.next_slot(), &evidence)?;
        let tx = Tx::Evidence(evidence);
        self.inputs.push(Input::Tx(tx.encode()));
        self.mempool.push(tx);
        Ok(offender)
    }

    /// Demo: validator `name` double votes in the last final slot, with a
    /// copied vote key, for a block that never existed, and the evidence is
    /// queued. The seat is slashed when the next block carries it.
    pub fn double_vote(&mut self, name: &str) -> Result<Evidence> {
        let name = name.to_ascii_lowercase();
        let slot = self
            .chain
            .next_slot()
            .checked_sub(1)
            .ok_or(Error::BadEvidence("no slot has passed yet"))?;
        let validator = self
            .validators
            .iter()
            .find(|v| v.name.eq_ignore_ascii_case(&name))
            .ok_or(Error::Malformed("validator name"))?;
        let real =
            crate::hash::shake::<32>("qwill/devnet/double-vote/a/v1", &[&slot.to_le_bytes()]);
        let fake =
            crate::hash::shake::<32>("qwill/devnet/double-vote/b/v1", &[&slot.to_le_bytes()]);
        let evidence = Evidence::new(
            validator.double_vote(slot, &real)?,
            validator.double_vote(slot, &fake)?,
        );
        self.submit_evidence(evidence.clone())?;
        Ok(evidence)
    }

    // ── Seats ───────────────────────────────────────────────────────────
    /// Applies for a seat in the validator set. The account (a wallet, or a validator
    /// that gave its seat up) must hold the network's seat bond; the chain locks it when the
    /// application goes into a block. The seat starts voting at the next new
    /// epoch that is far enough away. Returns that slot.
    pub fn join(&mut self, name: &str) -> Result<u64> {
        let name = name.to_ascii_lowercase();
        let address = self
            .address_of(&name)
            .ok_or(Error::Malformed("account name"))?;
        if self.chain.seats.holds(address) {
            return Err(Error::AlreadySeated(address));
        }
        if self.system.contains(&name) {
            return Err(Error::Malformed("account name (it belongs to the chain)"));
        }
        let have = self.chain.ledger.balance(address);
        let need = self.chain.params().seat_bond;
        if have < need {
            return Err(Error::InsufficientFunds { have, need });
        }
        if self.mempool.len() >= MAX_MEMPOOL {
            return Err(Error::MempoolFull(self.mempool.len()));
        }
        let chain = self.chain.chain_id();
        let earliest = self.chain.next_slot() + MIN_ACTIVATION_DELAY + ACTIVATION_SLACK;
        let first_slot = earliest.next_multiple_of(SLOTS_PER_EPOCH);
        self.chain.seats.check_join(first_slot)?;

        let bytes = if let Some(validator) = self.validators.iter_mut().find(|v| v.name == name) {
            // It held a seat before: apply again with a fresh vote key.
            let Action::Announce(bytes) = validator.reapply(first_slot, chain)?;
            bytes
        } else {
            // A wallet applies with its own identity, so its address stays the same.
            let seed = key_seed(self.secret.as_ref(), WALLET_DOMAIN, &name);
            let (applicant, bytes) =
                Validator::new_joining(&name, &seed, self.key_height, first_slot, chain)?;
            self.applicants.retain(|a| a.name != name);
            self.applicants.push(applicant);
            bytes
        };
        let tx = self.own(Tx::Announce(bytes));
        self.mempool.push(tx);
        self.inputs.push(Input::Join(name));
        Ok(first_slot)
    }

    /// Asks the account's seat to stop voting at the start of the next epoch. Its bond
    /// comes back in the same slot.
    pub fn leave(&mut self, name: &str) -> Result<()> {
        let address = self
            .address_of(name)
            .ok_or(Error::Malformed("account name"))?;
        self.chain.seats.check_exit(address)?;
        self.submit_as(name, Body::Leave).map(|_| ())
    }

    /// `(name, address, first slot)` for accounts that have applied for a seat
    /// and are still waiting for a block to carry the application.
    pub fn applicants(&self) -> Vec<(String, Address, u64)> {
        self.applicants
            .iter()
            .map(|a| (a.name.clone(), a.address, a.key_span().0))
            .collect()
    }

    // ── Vote keys ───────────────────────────────────────────────────────
    /// Asks a validator to start rotating its vote key now. Returns `false`
    /// if one is already on its way.
    pub fn rotate(&mut self, name: &str) -> Result<bool> {
        let slot = self.chain.next_slot();
        let chain = self.chain.chain_id();
        let validator = self
            .validators
            .iter_mut()
            .find(|v| v.name == name)
            .ok_or(Error::Malformed("validator name"))?;
        // Without a seat, a new key from this account would be read as an
        // application (see `Chain::accept_announcement`), not a rotation.
        if !self.chain.seats.holds(validator.address) {
            return Err(Error::NoSeat(validator.address));
        }
        match validator.rotate_now(slot, chain)? {
            Some(Action::Announce(bytes)) => {
                let tx = self.own(Tx::Announce(bytes));
                self.mempool.push(tx);
                self.inputs.push(Input::Rotate(name.to_string()));
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Whether the named validator is the flaky one.
    pub fn is_flaky(&self, name: &str) -> bool {
        self.validators
            .iter()
            .find(|v| v.name == name)
            .is_some_and(|v| matches!(v.behavior(), Behavior::Flaky { .. }))
    }

    /// Whether the named validator has a new vote key on its way.
    pub fn rotation_pending(&self, name: &str) -> bool {
        self.validators
            .iter()
            .find(|v| v.name == name)
            .is_some_and(Validator::rotation_pending)
    }

    /// Notes a played slot for the journal, with the clock reading the slot
    /// was played at (a replay reads it back, so blocks get the same times).
    fn record_step(&mut self, seen_ms: u64, voters: &[u8]) {
        self.inputs.push(Input::Step {
            seen_ms,
            voters: voters.to_vec(),
        });
    }

    // ── Playing a slot ──────────────────────────────────────────────────
    /// Plays one slot and says what happened.
    pub fn step(&mut self) -> SlotReport {
        let slot = self.chain.next_slot();
        // This machine's clock, or the reading the journal recorded.
        let now_ms = self.replay_now_ms.unwrap_or_else(clock_ms);
        self.housekeeping(slot);
        if self.traffic {
            self.make_traffic(slot);
        }
        let activated = self.chain.votekeys.activating_at(slot);
        let validators = self.chain.validators(slot).len();
        let report = |result| SlotReport {
            slot,
            validators,
            activated: activated.clone(),
            result,
        };

        let Some(leader) = self.chain.leader(slot) else {
            self.trusted_voters = None;
            self.record_step(now_ms, &[]);
            self.chain.skip_slot();
            return report(SlotResult::Skipped {
                leader: None,
                reason: "no validators can vote".into(),
            });
        };
        let silent = self
            .validators
            .iter()
            .find(|v| v.address == leader)
            .is_none_or(|v| !v.will_propose(slot));
        if silent {
            self.trusted_voters = None;
            self.record_step(now_ms, &[]);
            self.chain.skip_slot();
            return report(SlotResult::Skipped {
                leader: Some(leader),
                reason: "the leader stayed silent".into(),
            });
        }

        let block = self.build_block(slot, leader, now_ms);
        let id = block.hash();
        let set = self.chain.validators(slot);
        let result = match self.trusted_voters.take() {
            // Replaying the journal: these voted when the slot was first
            // played, and their votes were checked then.
            Some(mask) => {
                let voters: BTreeSet<Address> = self
                    .validators
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask.get(i / 8).is_some_and(|b| b & (1 << (i % 8)) != 0))
                    .map(|(_, v)| v.address)
                    .collect();
                self.record_step(now_ms, &mask);
                self.chain.finalize_trusted(&block, &voters)
            }
            None => {
                let mut votes = Vec::new();
                // A validator votes only for a block whose time its own clock
                // can accept (here they share one clock, so this is the rule
                // a networked validator applies).
                let time_ok = self.chain.check_block_time(&block, clock_ms()).is_ok();
                for v in &mut self.validators {
                    if !time_ok || !set.contains(&v.address) {
                        continue;
                    }
                    if let Some(vote) = v.vote(slot, &id) {
                        votes.push(vote);
                    }
                }
                // The parent's votes in the block were checked when the
                // parent was played (and may be unsigned after a replay).
                let result = self.chain.finalize_own(&block, &votes);

                // The journal keeps the votes the chain COUNTED (they all
                // verified), not every vote returned: a replay trusts this
                // mask, so it must reach exactly the same outcome. A slot
                // that failed keeps an empty mask, and replays as a skip
                // (QW-10).
                let mut mask = vec![0u8; self.validators.len().div_ceil(8)];
                if let Ok(done) = &result {
                    for (i, v) in self.validators.iter().enumerate() {
                        if done.voters.contains(&v.address) {
                            mask[i / 8] |= 1 << (i % 8);
                        }
                    }
                }
                self.record_step(now_ms, &mask);
                result
            }
        };

        match result {
            Ok(done) => {
                self.learn_from(&done.txs);
                report(SlotResult::Finalized(done))
            }
            Err(error) => {
                self.chain.skip_slot();
                // The block did not make it; its transactions get another try.
                let mut again = block.txs;
                again.append(&mut self.mempool);
                self.mempool = again;
                report(SlotResult::Skipped {
                    leader: Some(leader),
                    reason: error.to_string(),
                })
            }
        }
    }

    // ── Internals ───────────────────────────────────────────────────────
    /// Lets every validator rotate keys; announcements join the waiting list.
    fn housekeeping(&mut self, slot: u64) {
        // An application whose epoch has come and gone without being accepted is dead.
        self.applicants.retain(|a| a.key_span().0 > slot);
        let chain = self.chain.chain_id();
        let mut announced = Vec::new();
        for validator in &mut self.validators {
            // Only a seat holder keeps its vote key fresh; one that left would
            // have its rotation refused as a new application.
            if !self.chain.seats.holds(validator.address) {
                continue;
            }
            if let Ok((_, actions)) = validator.maintain(slot, chain) {
                for action in actions {
                    match action {
                        Action::Announce(bytes) => announced.push(Tx::Announce(bytes)),
                    }
                }
            }
        }
        for tx in announced {
            let tx = self.own(tx);
            self.mempool.push(tx);
        }
    }

    /// Picks waiting transactions the chain will accept, up to the block limit.
    fn build_block(&mut self, slot: u64, proposer: Address, now_ms: u64) -> Block {
        let mut nonces = BTreeMap::new();
        let mut txs = Vec::new();
        let mut later = Vec::new();
        let mut gas = 0u64;
        // Once one waits, the rest wait too: a sender's later transactions
        // must not overtake an earlier one (their numbers would be wrong).
        let mut full = false;
        // Key announcements go first and never wait behind traffic: a
        // rotation that misses its window used to halt the chain (QW-02).
        let (announcements, rest): (Vec<Tx>, Vec<Tx>) = std::mem::take(&mut self.mempool)
            .into_iter()
            .partition(|tx| matches!(tx, Tx::Announce(_) | Tx::Evidence(_)));
        for tx in announcements {
            if self.chain.admit(slot, &tx, &mut nonces).is_ok() {
                txs.push(tx);
            } else if let Tx::Announce(bytes) = &tx {
                // Refused (too late, say): tell the validator, so it keeps its
                // current key and announces again.
                if let Ok(verified) = crate::announce::verify(self.chain.chain_id(), bytes) {
                    if let Some(v) = self
                        .validators
                        .iter_mut()
                        .find(|v| v.address == verified.account)
                    {
                        v.announcement_failed();
                    }
                }
            }
        }
        // Higher tips first (a proposer's own interest, as on Ethereum);
        // the sort is stable, so equal tips keep their order, and one
        // sender's transactions (which share a tip in practice) stay in
        // number order.
        let mut rest = rest;
        rest.sort_by_key(|tx| match tx {
            Tx::Signed(signed) => std::cmp::Reverse(signed.caps().tip_per_gas),
            _ => std::cmp::Reverse(0),
        });
        let base_fee = self.chain.base_fee();
        for tx in rest {
            let asks = tx_gas(&tx);
            // Priced below the base fee: it waits for the fee to come down.
            if let Tx::Signed(signed) = &tx {
                if signed.caps().max_fee_per_gas < base_fee {
                    later.push(tx);
                    continue;
                }
            }
            full = full
                || txs.len() >= block_capacity()
                || gas + asks > crate::settings::BLOCK_GAS_LIMIT;
            if full {
                later.push(tx);
            } else if self.chain.admit(slot, &tx, &mut nonces).is_ok() {
                gas += asks;
                txs.push(tx);
            } // anything the chain refuses is dropped
        }
        self.mempool = later;
        Block {
            slot,
            parent: self.chain.head(),
            proposer,
            // Later than the parent even if this clock is behind it.
            time_ms: now_ms.max(self.chain.head_time_ms() + 1),
            state_root: self.chain.state_root(),
            last_commit: self.chain.head_votes().to_vec(),
            txs,
        }
    }

    /// Learns what the chain did with announcements: an accepted application
    /// turns its applicant into a validator, and a refused one is forgotten
    /// (a validator is told, so it can try again).
    fn learn_from(&mut self, txs: &[TxReport]) {
        for tx in txs {
            let (TxKind::Announce, Some(sender)) = (&tx.kind, tx.sender) else {
                continue;
            };
            match &tx.outcome {
                TxOutcome::Announced { joined: true, .. } => {
                    self.seat_applicant(sender);
                    // A validator that left and applied again waits with its
                    // new key as `next`: the chain has it now.
                    if let Some(v) = self.validators.iter_mut().find(|v| v.address == sender) {
                        v.announcement_registered();
                    }
                }
                TxOutcome::Announced { joined: false, .. } => {
                    if let Some(v) = self.validators.iter_mut().find(|v| v.address == sender) {
                        v.announcement_registered();
                    }
                }
                TxOutcome::Rejected { .. } => {
                    self.applicants.retain(|a| a.address != sender);
                    if let Some(v) = self.validators.iter_mut().find(|v| v.address == sender) {
                        v.announcement_failed();
                    }
                }
                _ => {}
            }
        }
    }

    /// The chain accepted this applicant: it is a validator now, not a wallet.
    fn seat_applicant(&mut self, who: Address) {
        if let Some(index) = self.applicants.iter().position(|a| a.address == who) {
            let applicant = self.applicants.remove(index);
            self.wallets.retain(|w| w.address != who);
            self.validators.push(applicant);
        }
    }

    /// The number a new transaction from `name` must carry: the ledger's
    /// count plus transactions of theirs already waiting.
    fn next_nonce(&self, name: &str) -> Result<u64> {
        let address = self
            .address_of(name)
            .ok_or(Error::Malformed("account name"))?;
        Ok(self.next_nonce_of(address))
    }

    /// The same, for any address.
    pub fn next_nonce_of(&self, address: Address) -> u64 {
        let chain = self.chain.chain_id();
        let waiting = self
            .mempool
            .iter()
            .filter(|tx| matches!(tx, Tx::Signed(s) if s.sender(chain).ok() == Some(address)))
            .count() as u64;
        self.chain.ledger.nonce(address) + waiting
    }

    /// A little demo activity so a new chain has something to show.
    fn make_traffic(&mut self, slot: u64) {
        let count = self.founders;
        if count < 2 {
            return;
        }
        let index = slot as usize % count;
        let (from, to) = (
            self.validators[index].name.clone(),
            self.validators[(index + 1) % count].address,
        );

        // Everyone passes a little to the next validator in a ring, one
        // transfer a slot. It pays the fee like any other transaction.
        if slot >= 1 {
            let amount = (1 + slot % 9) as u128 * RING_UNIT;
            let _ = self.submit_own(
                &from,
                Body::Transfer {
                    coin: Coin::Native,
                    to,
                    amount,
                },
            );
        }
    }
}

/// This machine's clock: milliseconds since 1970 (UTC).
fn clock_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Whether two transactions say the same thing (same sender, number and body,
/// or the same announcement), whatever their signatures.
fn same_content(a: &Tx, b: &Tx) -> bool {
    match (a, b) {
        (Tx::Signed(a), Tx::Signed(b)) => {
            a.nonce == b.nonce
                && a.body == b.body
                && crate::address::address_of_wire(&a.wire).ok()
                    == crate::address::address_of_wire(&b.wire).ok()
        }
        (Tx::Evidence(a), Tx::Evidence(b)) => a == b,
        (Tx::Announce(a), Tx::Announce(b)) => {
            crate::announce::content(a).is_some()
                && crate::announce::content(a) == crate::announce::content(b)
        }
        _ => false,
    }
}
