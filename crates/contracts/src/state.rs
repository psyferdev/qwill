//! `State`: one contract's storage on its own, and the simplest way to run a
//! contract's code against it.
//!
//! On the chain a contract runs inside a transaction's journal, next to every
//! other contract (see `world.rs`). `State` is the same thing with nobody else
//! around: one contract, no coins, no other contracts to call. It is what the
//! contract tests use, and what the chain keeps as each contract's committed
//! storage.
//!
//! Dev notes:
//! - **Calls are atomic.** `State::call` runs your code against a fresh
//!   journal. If your code returns `Ok`, every write lands at once. If it
//!   returns `Err` (or runs out of gas), nothing lands and no events are
//!   emitted. You never have to "undo" half a transfer.
//! - **Dry runs.** `dry_run` does everything `call` does and then throws the
//!   writes away. Use it for read-only queries and for "what would happen
//!   if" checks (the equivalent of Ethereum's `eth_call`).
//! - **Deterministic by construction.** Storage is a `BTreeMap` (sorted), not
//!   a `HashMap` (random order), and nothing here reads a clock, a random
//!   number or the network. Every node that replays the same calls ends with
//!   byte-identical state. This is the property a chain cannot live without.
//! - Here the contract's own address (`ctx.me()`) is `Address::ZERO`, every
//!   balance is 0, and calling another contract fails with `NoSuchContract`.
//! - Gas is charged even when a call fails, so a failing call is not free.

use crate::context::Context;
use crate::error::{Error, Result};
use crate::gas;
use crate::types::{Address, Amount};
use crate::world::{Asset, Backend, Call, CodeHash, HashKind, Journal, Outcome};
use std::collections::BTreeMap;

/// Raw storage: encoded key to encoded value.
pub(crate) type Map = BTreeMap<Vec<u8>, Vec<u8>>;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct State {
    map: Map,
}

/// The world as a lone `State` sees it: its own storage and nothing else.
struct Alone<'a> {
    map: &'a Map,
}

impl Backend for Alone<'_> {
    fn storage(&self, contract: Address, key: &[u8]) -> Option<Vec<u8>> {
        (contract == Address::ZERO)
            .then(|| self.map.get(key).cloned())
            .flatten()
    }
    fn balance(&self, _who: Address, asset: Asset) -> Option<Amount> {
        (asset == Asset::NATIVE).then_some(0)
    }
    fn code_of(&self, _contract: Address) -> Option<CodeHash> {
        None
    }
    fn has_code(&self, _code: &CodeHash) -> bool {
        false
    }
    fn contract_address(&self, _deployer: Address, _salt: u64, _code: &CodeHash) -> Address {
        Address::ZERO
    }
    fn run(&self, _code: &CodeHash, _ctx: &mut Context<'_>, _input: &[u8]) -> Result<Vec<u8>> {
        Err(Error::NoSuchContract)
    }
    fn hash(&self, _kind: HashKind, _data: &[u8]) -> Option<[u8; 32]> {
        None
    }
    fn verify(
        &self,
        _signature: &[u8],
        _message: &[u8],
        _verifier: Address,
    ) -> Result<Option<Address>> {
        Err(Error::Unsupported)
    }
}

impl State {
    /// Runs `run` as `caller` in chain slot `slot`, allowing up to `gas_limit`
    /// gas. Changes are kept only if `run` returns `Ok`.
    pub fn call<T>(
        &mut self,
        caller: Address,
        slot: u64,
        gas_limit: u64,
        run: impl FnOnce(&mut Context<'_>) -> Result<T>,
    ) -> Outcome<T> {
        let (outcome, journal) = self.execute(caller, slot, gas_limit, false, run);
        if outcome.result.is_ok() {
            let changes = journal.finish();
            for (key, value) in changes.storage.into_values().flatten() {
                self.apply(key, value);
            }
        }
        outcome
    }

    /// Like `call`, but never changes the state. The outcome shows what the
    /// call would have done, events and gas included.
    pub fn dry_run<T>(
        &self,
        caller: Address,
        slot: u64,
        gas_limit: u64,
        run: impl FnOnce(&mut Context<'_>) -> Result<T>,
    ) -> Outcome<T> {
        self.execute(caller, slot, gas_limit, false, run).0
    }

    /// Read-only query. Cannot change state, and the type system enforces it:
    /// `run` only receives a `&Context`.
    pub fn view<T>(&self, run: impl FnOnce(&Context<'_>) -> Result<T>) -> Result<T> {
        self.execute(Address::ZERO, 0, gas::VIEW_LIMIT, true, |ctx| run(ctx))
            .0
            .result
    }

    /// One stored value, by its encoded key.
    pub fn get(&self, key: &[u8]) -> Option<&Vec<u8>> {
        self.map.get(key)
    }

    /// Writes (`Some`) or deletes (`None`) one value. For the chain, applying
    /// a finished transaction's journal; contracts never call this.
    pub fn apply(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) {
        match value {
            Some(value) => {
                self.map.insert(key, value);
            }
            None => {
                self.map.remove(&key);
            }
        }
    }

    /// Number of stored values. Handy for checking that state stays small.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Every stored value, in key order (for saving and comparing state).
    pub fn entries(&self) -> impl Iterator<Item = (&Vec<u8>, &Vec<u8>)> {
        self.map.iter()
    }

    /// Runs the call against a fresh journal and hands both back.
    fn execute<T>(
        &self,
        caller: Address,
        slot: u64,
        gas_limit: u64,
        read_only: bool,
        run: impl FnOnce(&mut Context<'_>) -> Result<T>,
    ) -> (Outcome<T>, Journal) {
        let backend = Alone { map: &self.map };
        let mut journal = Journal::new();
        let start = journal.checkpoint();
        let call = Call {
            to: Address::ZERO,
            caller,
            origin: caller,
            value: &[],
            gas_limit,
            slot,
            read_only,
        };
        let (result, gas_used) = {
            let mut ctx = Context::new(&backend, &mut journal, &call);
            let result = run(&mut ctx);
            (result, ctx.gas_used())
        };
        let (emitters, events) = if result.is_ok() {
            journal.events_since(start).iter().cloned().unzip()
        } else {
            journal.revert(start);
            (Vec::new(), Vec::new())
        };
        (
            Outcome {
                result,
                events,
                emitters,
                gas_used,
            },
            journal,
        )
    }
}
