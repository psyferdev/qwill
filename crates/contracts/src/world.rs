//! The world a contract runs in: other contracts, coins, and one journal per
//! transaction that can undo any part of it.
//!
//! ```text
//!   transaction ──► execute(A) ──► A's code ──ctx.call──► execute(B) ──► B's code
//!                       │                                     │
//!                       └──────────── one Journal ────────────┘
//!         storage writes · coin moves · new contracts · events · the call stack
//! ```
//!
//! | Ethereum                       | Here                                   |
//! |--------------------------------|----------------------------------------|
//! | `CALL` with value              | `ctx.call(contract, input, gas, &value)`  |
//! | `STATICCALL`                   | `ctx.view_call(contract, input, gas)`     |
//! | `CREATE2`                      | `ctx.deploy(code_hash, salt, init, …)` |
//! | `address(this)`, `tx.origin`   | `ctx.me()`, `ctx.origin()`             |
//! | `msg.value`                    | `ctx.value(asset)`, `ctx.values()`     |
//! | `addr.balance`, `transfer`     | `ctx.balance(who, asset)`, `ctx.transfer(..)` |
//! | `keccak256`, `sha256`          | `ctx.hash(HashKind::Keccak256, data)`  |
//! | `ecrecover`                    | `ctx.verify(public_key, message, signature)` (post-quantum) |
//! | `LOG0..LOG4`                   | `ctx.log(&topics, data)`               |
//!
//! Dev notes:
//! - **One journal per transaction.** Every write, coin move, new contract and
//!   event goes into the `Journal`, and each one records how to undo itself.
//!   A call takes a checkpoint first; if the call fails, everything after the
//!   checkpoint is undone, and nothing before it. So a failed inner call
//!   costs the caller only gas, and the caller decides what happens next:
//!   carry on, or fail too (with `?`). That is Ethereum's revert model.
//! - **The chain applies the journal only at the end** (`Journal::finish`),
//!   and only if the whole transaction succeeded. Until then the real state
//!   is never touched: `Backend` is read-only.
//! - **No reentrancy by default.** A contract that is already running further
//!   up the call stack cannot be called again, which rules out the classic
//!   reentrancy drain (the DAO hack). A contract that wants callbacks says so
//!   with `ctx.allow_reentry(true)`.
//! - **Gas.** A call is given at most 63/64 of what the caller has left
//!   (EIP-150), so the caller always keeps enough to handle a failure, and
//!   depth is limited twice over (`MAX_CALL_DEPTH` too).
//! - **Value is checked, never created.** Coins only move between accounts
//!   and contracts; nothing here can mint. A contract's coins are an ordinary
//!   balance at its address.
//! - **Determinism.** Everything is in `BTreeMap`s and `Vec`s in call order.
//!   Hashing and signature checks are done by the chain (`Backend`), so this
//!   crate keeps its no-dependencies rule.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::event::Event;
use crate::key::key;
use crate::types::{Address, Amount};
use std::collections::BTreeMap;

/// Calls can nest this deep, counting the first.
pub const MAX_CALL_DEPTH: usize = 32;
/// Most different coins one call can carry.
pub const MAX_VALUE_ITEMS: usize = 8;
/// The storage label a contract sets to accept calls while it is already running.
pub const REENTRY_LABEL: &[u8] = b"qwill/reentry";

/// A coin or asset, by id. `NATIVE` (0) is the chain's own coin; other
/// assets, if a chain adds them, get the ids after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Asset(pub u64);

impl Asset {
    /// The chain's native coin: fees, payments, rewards, bonds.
    pub const NATIVE: Asset = Asset(0);
}

/// Coins attached to a call: which, and how much (in the smallest unit).
pub type Value = Vec<(Asset, Amount)>;

/// What code a contract runs: the hash the chain gave its code.
pub type CodeHash = [u8; 32];

/// The hash functions a contract can ask the chain for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashKind {
    Sha256,
    Sha3_256,
    /// Ethereum's `keccak256` (the pre-standard SHA-3), for compatibility.
    Keccak256,
    Blake3,
}

impl HashKind {
    pub const fn from_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::Sha256),
            1 => Some(Self::Sha3_256),
            2 => Some(Self::Keccak256),
            3 => Some(Self::Blake3),
            _ => None,
        }
    }

    pub const fn id(self) -> u32 {
        match self {
            Self::Sha256 => 0,
            Self::Sha3_256 => 1,
            Self::Keccak256 => 2,
            Self::Blake3 => 3,
        }
    }
}

/// What the chain gives a transaction to run against. Read-only: every
/// change goes into the `Journal`, and the chain applies it at the end.
pub trait Backend {
    /// A contract's stored value, as of the start of the transaction.
    fn storage(&self, contract: Address, key: &[u8]) -> Option<Vec<u8>>;
    /// A balance, or `None` if there is no such asset.
    fn balance(&self, who: Address, asset: Asset) -> Option<Amount>;
    /// The code a contract runs, or `None` if there is no contract there.
    fn code_of(&self, contract: Address) -> Option<CodeHash>;
    /// Whether this code is on the chain (so it can be copied).
    fn has_code(&self, code: &CodeHash) -> bool;
    /// Where a contract made from `code` by `deployer` with `salt` lives.
    fn contract_address(&self, deployer: Address, salt: u64, code: &CodeHash) -> Address;
    /// Runs `code` with `ctx` (a native contract, or a RISC-V program in the VM).
    fn run(&self, code: &CodeHash, ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>>;
    /// `None` if this backend cannot hash.
    fn hash(&self, kind: HashKind, data: &[u8]) -> Option<[u8; 32]>;
    /// Checks a post-quantum signature in the chain's wire format
    /// (`[scheme id][public key][signature]`) over `message`, signed for
    /// `verifier` (the contract asking) on this chain. Returns the signer's
    /// address if it is valid. `Err(Unsupported)` if this backend cannot
    /// check signatures.
    fn verify(
        &self,
        signature: &[u8],
        message: &[u8],
        verifier: Address,
    ) -> Result<Option<Address>>;

    /// Gas for checking `signature`, charged before it is checked. Some
    /// schemes take several times longer than others (QW-25).
    fn verify_gas(&self, _signature: &[u8]) -> u64 {
        crate::gas::VERIFY
    }
}

#[derive(Debug, Clone)]
enum Undo {
    Storage {
        contract: Address,
        key: Vec<u8>,
        before: Option<Option<Vec<u8>>>,
    },
    Balance {
        who: Address,
        asset: Asset,
        before: Option<Amount>,
    },
    Created(Address),
}

/// One contract's writes from a transaction: `None` means delete.
pub type Writes = Vec<(Vec<u8>, Option<Vec<u8>>)>;

/// A point to roll back to.
#[derive(Debug, Clone, Copy)]
pub struct Checkpoint {
    undo: usize,
    events: usize,
}

/// What one call frame was: a contract calling another (or the
/// transaction calling the first), or a contract being made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Call,
    /// A read-only call (`view_call`): nothing it does may stick.
    View,
    Create,
}

/// One call made while a transaction ran, for explorers ("internal
/// transactions"). Kept in the order the calls started; a failed call is
/// kept too, with its error. Not part of what the chain agrees on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// 0 for the transaction's own call, 1 for a call it made, and so on.
    pub depth: u8,
    pub kind: FrameKind,
    pub from: Address,
    /// The contract called, or made.
    pub to: Address,
    pub value: Vec<(Asset, Amount)>,
    /// The call data's first byte (the method), if there was any.
    pub method: Option<u8>,
    pub input_len: u32,
    pub gas_used: u64,
    /// `Error::code` of a failed call; `None` if it worked.
    pub error: Option<u8>,
}

/// One transaction's changes, so far.
#[derive(Debug, Default)]
pub struct Journal {
    /// Changed storage: `None` means deleted.
    storage: BTreeMap<(Address, Vec<u8>), Option<Vec<u8>>>,
    /// Changed balances, as their new totals.
    balances: BTreeMap<(Address, Asset), Amount>,
    /// Contracts made during this transaction, and their code.
    created: BTreeMap<Address, CodeHash>,
    undo: Vec<Undo>,
    events: Vec<(Address, Event)>,
    /// The contracts running right now, outermost first.
    stack: Vec<Address>,
    /// Every call frame, in the order they started. Never rolled back.
    calls: Vec<Frame>,
    /// Creates under way: a contract's setup call is nested in its create.
    creating: u8,
}

/// Everything a finished transaction changed, for the chain to apply.
#[derive(Debug, Default)]
pub struct Changes {
    /// Storage writes, by contract; `None` means delete.
    pub storage: BTreeMap<Address, Writes>,
    /// New balance totals.
    pub balances: Vec<(Address, Asset, Amount)>,
    /// New contracts and their code (apply these before `storage`).
    pub created: Vec<(Address, CodeHash)>,
    /// Every event that survived, in order, with the contract that emitted it.
    pub events: Vec<(Address, Event)>,
}

impl Journal {
    pub fn new() -> Self {
        Self::default()
    }

    /// The call frames recorded so far (see `Frame`), leaving none.
    pub fn take_calls(&mut self) -> Vec<Frame> {
        std::mem::take(&mut self.calls)
    }

    fn start_frame(
        &mut self,
        kind: FrameKind,
        from: Address,
        to: Address,
        value: &[(Asset, Amount)],
        input: &[u8],
    ) -> usize {
        self.calls.push(Frame {
            depth: u8::try_from(self.stack.len())
                .unwrap_or(u8::MAX)
                .saturating_add(self.creating),
            kind,
            from,
            to,
            value: value.to_vec(),
            method: input.first().copied(),
            input_len: u32::try_from(input.len()).unwrap_or(u32::MAX),
            gas_used: 0,
            error: None,
        });
        self.calls.len() - 1
    }

    fn end_frame<T>(&mut self, at: usize, outcome: &Outcome<T>) {
        if let Some(frame) = self.calls.get_mut(at) {
            frame.gas_used = outcome.gas_used;
            frame.error = outcome.result.as_ref().err().map(Error::code);
        }
    }

    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            undo: self.undo.len(),
            events: self.events.len(),
        }
    }

    /// Undoes everything since `point`.
    pub fn revert(&mut self, point: Checkpoint) {
        while self.undo.len() > point.undo {
            match self.undo.pop().expect("checked length") {
                Undo::Storage {
                    contract,
                    key,
                    before,
                } => {
                    let slot = (contract, key);
                    match before {
                        Some(value) => {
                            self.storage.insert(slot, value);
                        }
                        None => {
                            self.storage.remove(&slot);
                        }
                    }
                }
                Undo::Balance { who, asset, before } => match before {
                    Some(amount) => {
                        self.balances.insert((who, asset), amount);
                    }
                    None => {
                        self.balances.remove(&(who, asset));
                    }
                },
                Undo::Created(address) => {
                    self.created.remove(&address);
                }
            }
        }
        self.events.truncate(point.events);
    }

    /// The events since `point`, in order, with their contracts.
    pub fn events_since(&self, point: Checkpoint) -> &[(Address, Event)] {
        &self.events[point.events..]
    }

    pub fn get(&self, backend: &dyn Backend, contract: Address, key: &[u8]) -> Option<Vec<u8>> {
        match self.storage.get(&(contract, key.to_vec())) {
            Some(value) => value.clone(),
            None => backend.storage(contract, key),
        }
    }

    pub fn put(&mut self, contract: Address, key: Vec<u8>, value: Option<Vec<u8>>) {
        let before = self.storage.insert((contract, key.clone()), value);
        self.undo.push(Undo::Storage {
            contract,
            key,
            before,
        });
    }

    pub fn balance(&self, backend: &dyn Backend, who: Address, asset: Asset) -> Result<Amount> {
        match self.balances.get(&(who, asset)) {
            Some(amount) => Ok(*amount),
            None => backend.balance(who, asset).ok_or(Error::UnknownAsset),
        }
    }

    fn set_balance(&mut self, who: Address, asset: Asset, amount: Amount) {
        let before = self.balances.insert((who, asset), amount);
        self.undo.push(Undo::Balance { who, asset, before });
    }

    /// Moves coins. Never creates any: the total is the same after.
    pub fn transfer(
        &mut self,
        backend: &dyn Backend,
        from: Address,
        to: Address,
        asset: Asset,
        amount: Amount,
    ) -> Result<()> {
        let have = self.balance(backend, from, asset)?;
        if have < amount {
            return Err(Error::InsufficientBalance { have, need: amount });
        }
        if from == to || amount == 0 {
            return Ok(());
        }
        let theirs = self.balance(backend, to, asset)?;
        let theirs = theirs.checked_add(amount).ok_or(Error::Overflow)?;
        self.set_balance(from, asset, have - amount);
        self.set_balance(to, asset, theirs);
        Ok(())
    }

    pub fn code_of(&self, backend: &dyn Backend, contract: Address) -> Option<CodeHash> {
        self.created
            .get(&contract)
            .copied()
            .or_else(|| backend.code_of(contract))
    }

    fn emit(&mut self, contract: Address, event: Event) {
        self.events.push((contract, event));
    }

    /// Events this transaction has kept so far.
    fn event_count(&self) -> usize {
        self.events.len()
    }

    /// The contracts running right now, outermost first.
    pub fn stack(&self) -> &[Address] {
        &self.stack
    }

    /// Everything this transaction changed, ready to apply.
    pub fn finish(self) -> Changes {
        let mut storage: BTreeMap<Address, Writes> = BTreeMap::new();
        for ((contract, key), value) in self.storage {
            storage.entry(contract).or_default().push((key, value));
        }
        Changes {
            storage,
            balances: self
                .balances
                .into_iter()
                .map(|((who, asset), amount)| (who, asset, amount))
                .collect(),
            created: self.created.into_iter().collect(),
            events: self.events,
        }
    }
}

/// One call into a contract.
#[derive(Debug, Clone)]
pub struct Call<'v> {
    pub to: Address,
    pub caller: Address,
    /// Who signed the transaction.
    pub origin: Address,
    pub value: &'v [(Asset, Amount)],
    pub gas_limit: u64,
    pub slot: u64,
    /// A `view_call`: nothing may be written, emitted or moved.
    pub read_only: bool,
}

/// What a call produced.
#[derive(Debug)]
pub struct Outcome<T> {
    /// The contract's return value, or why it failed.
    pub result: Result<T>,
    /// Every event the call (and the calls it made) emitted, in order. Empty
    /// if the call failed.
    pub events: Vec<Event>,
    /// Which contract emitted each event, in the same order.
    pub emitters: Vec<Address>,
    /// Charged whether or not the call succeeded.
    pub gas_used: u64,
}

impl<T> Outcome<T> {
    fn failed(error: Error, gas_used: u64) -> Self {
        Self {
            result: Err(error),
            events: Vec::new(),
            emitters: Vec::new(),
            gas_used,
        }
    }
}

/// Runs one call: checks it may happen, moves its value, runs the code, and
/// undoes all of it if the code fails. Recorded as a call frame.
pub fn execute(
    backend: &dyn Backend,
    journal: &mut Journal,
    call: Call<'_>,
    input: &[u8],
) -> Outcome<Vec<u8>> {
    let kind = if call.read_only {
        FrameKind::View
    } else {
        FrameKind::Call
    };
    let at = journal.start_frame(kind, call.caller, call.to, call.value, input);
    let outcome = execute_frame(backend, journal, call, input);
    journal.end_frame(at, &outcome);
    outcome
}

fn execute_frame(
    backend: &dyn Backend,
    journal: &mut Journal,
    call: Call<'_>,
    input: &[u8],
) -> Outcome<Vec<u8>> {
    let Some(code) = journal.code_of(backend, call.to) else {
        return Outcome::failed(Error::NoSuchContract, 0);
    };
    if journal.stack.len() >= MAX_CALL_DEPTH {
        return Outcome::failed(Error::CallTooDeep, 0);
    }
    if journal.stack.contains(&call.to) && !reentry_allowed(backend, journal, call.to) {
        return Outcome::failed(Error::Reentrant, 0);
    }
    if call.value.len() > MAX_VALUE_ITEMS {
        return Outcome::failed(Error::BadInput, 0);
    }
    if call.read_only && call.value.iter().any(|(_, amount)| *amount > 0) {
        return Outcome::failed(Error::ReadOnly, 0);
    }

    let start = journal.checkpoint();
    for (asset, amount) in call.value {
        if let Err(error) = journal.transfer(backend, call.caller, call.to, *asset, *amount) {
            journal.revert(start);
            return Outcome::failed(error, 0);
        }
    }

    journal.stack.push(call.to);
    let (result, gas_used) = {
        let mut ctx = Context::new(backend, journal, &call);
        let result = backend.run(&code, &mut ctx, input);
        (result, ctx.gas_used())
    };
    journal.stack.pop();

    match result {
        Ok(output) => {
            let (emitters, events) = journal.events_since(start).iter().cloned().unzip();
            Outcome {
                result: Ok(output),
                events,
                emitters,
                gas_used,
            }
        }
        Err(error) => {
            journal.revert(start);
            Outcome::failed(error, gas_used)
        }
    }
}

/// One deploy of code already on the chain: make the contract, then run its
/// setup call (with `value`, from `deployer`). All or nothing.
#[derive(Debug, Clone)]
pub struct Create<'v> {
    pub deployer: Address,
    pub origin: Address,
    pub code: CodeHash,
    pub salt: u64,
    pub value: &'v [(Asset, Amount)],
    pub gas_limit: u64,
    pub slot: u64,
}

pub fn create(
    backend: &dyn Backend,
    journal: &mut Journal,
    deploy: Create<'_>,
    init: &[u8],
) -> Outcome<Address> {
    // The frame names the address it makes; its setup call is a frame of its
    // own, nested inside it.
    let address = backend.contract_address(deploy.deployer, deploy.salt, &deploy.code);
    let at = journal.start_frame(
        FrameKind::Create,
        deploy.deployer,
        address,
        deploy.value,
        &[],
    );
    journal.creating = journal.creating.saturating_add(1);
    let outcome = create_frame(backend, journal, deploy, init);
    journal.creating -= 1;
    journal.end_frame(at, &outcome);
    outcome
}

fn create_frame(
    backend: &dyn Backend,
    journal: &mut Journal,
    deploy: Create<'_>,
    init: &[u8],
) -> Outcome<Address> {
    if !backend.has_code(&deploy.code) {
        return Outcome::failed(Error::NoSuchCode, 0);
    }
    let address = backend.contract_address(deploy.deployer, deploy.salt, &deploy.code);
    if journal.code_of(backend, address).is_some() {
        return Outcome::failed(Error::ContractExists, 0);
    }
    let start = journal.checkpoint();
    journal.created.insert(address, deploy.code);
    journal.undo.push(Undo::Created(address));
    let outcome = execute(
        backend,
        journal,
        Call {
            to: address,
            caller: deploy.deployer,
            origin: deploy.origin,
            value: deploy.value,
            gas_limit: deploy.gas_limit,
            slot: deploy.slot,
            read_only: false,
        },
        init,
    );
    if outcome.result.is_err() {
        journal.revert(start);
    }
    Outcome {
        result: outcome.result.map(|_| address),
        events: outcome.events,
        emitters: outcome.emitters,
        gas_used: outcome.gas_used,
    }
}

fn reentry_allowed(backend: &dyn Backend, journal: &Journal, contract: Address) -> bool {
    journal
        .get(backend, contract, &key(&[REENTRY_LABEL]))
        .as_deref()
        == Some(&[1])
}

impl Context<'_> {
    pub(crate) fn emit_raw(&mut self, event: Event) {
        let me = self.me();
        self.journal_mut().emit(me, event);
    }

    pub(crate) fn events_so_far(&mut self) -> usize {
        self.journal_mut().event_count()
    }
}
