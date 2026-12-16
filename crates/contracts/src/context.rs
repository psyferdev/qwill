//! `Context`: everything a contract can see and do during one call.
//!
//! This is the whole API between a contract and the chain. If a contract can only
//! touch `Context`, it cannot touch anything else.
//!
//! | Solidity                 | Here                               |
//! |--------------------------|------------------------------------|
//! | `msg.sender`             | `ctx.caller()`                     |
//! | `address(this)`          | `ctx.me()`                         |
//! | `tx.origin`              | `ctx.origin()`                     |
//! | `msg.value`              | `ctx.value(asset)`                 |
//! | `block.number`           | `ctx.slot()`                       |
//! | `view` function          | takes `&Context` (cannot write)    |
//! | state-changing function  | takes `&mut Context`               |
//! | `emit Event(...)`        | `ctx.emit(Event::...)`, `ctx.log(..)` |
//! | `initializer` modifier   | `ctx.init_once(label)`             |
//! | calling another contract | `ctx.call(..)`, `ctx.view_call(..)` |
//! | `new Contract{salt: s}`  | `ctx.deploy(code_hash, s, ..)`     |
//!
//! This file is the **native** Context: it runs a contract against the chain's
//! journal (see `world.rs`). Inside the VM the same API exists in
//! `guest.rs`, where each method calls out to the host. The typed helpers
//! (`get_u128`, `set_bool`, `init_once`, ...) are shared by both and live in
//! `context_typed.rs`.
//!
//! Dev notes:
//! - **Zero is the default, and zero is never stored.** `get_u128` returns 0
//!   for a missing key, and `set_u128(.., 0)` deletes the key. Same for bools
//!   (`false`). A wallet that spends everything leaves no trace in state,
//!   which is exactly what a chain that wants the smallest state should do.
//! - **Keys are built from parts**: `ctx.get_u128(&[b"token/balance", &who.0])`.
//!   Each part is length-prefixed (see `key.rs`), so `["a", "bc"]` and
//!   `["ab", "c"]` can never produce the same key. The first part is the
//!   module's label; every module uses its own, which is how composed modules
//!   avoid stepping on each other.
//! - Reads take `&self` and writes take `&mut self`. Gas is tracked in a
//!   `Cell` so that reads can still be charged; that is why a read-only
//!   function can honestly be typed `fn(&Context)`.
//! - Writes go into the transaction's journal and are undone if this call
//!   (or the transaction) fails. See `world.rs` and `state.rs`.
//! - A `view_call` sets `read_only` for the whole call below it: writes,
//!   events and coin moves fail with `ReadOnly`.

use crate::error::{Error, Result};
use crate::event::{Event, MAX_EVENTS_PER_TX, MAX_LOG_DATA, MAX_TOPICS};
use crate::gas;
use crate::key::key;
use crate::types::{Address, Amount, MAX_VALUE_LEN};
use crate::world::{
    self, Asset, Backend, Call, CodeHash, Create, HashKind, Journal, REENTRY_LABEL,
};
use std::cell::Cell;

pub struct Context<'a> {
    backend: &'a dyn Backend,
    journal: &'a mut Journal,
    me: Address,
    caller: Address,
    origin: Address,
    value: Vec<(Asset, Amount)>,
    slot: u64,
    read_only: bool,
    gas_limit: u64,
    gas_left: Cell<u64>,
}

impl<'a> Context<'a> {
    pub(crate) fn new(backend: &'a dyn Backend, journal: &'a mut Journal, call: &Call<'_>) -> Self {
        Self {
            backend,
            journal,
            me: call.to,
            caller: call.caller,
            origin: call.origin,
            value: call.value.to_vec(),
            slot: call.slot,
            read_only: call.read_only,
            gas_limit: call.gas_limit,
            gas_left: Cell::new(call.gas_limit),
        }
    }

    pub(crate) fn gas_used(&self) -> u64 {
        self.gas_limit - self.gas_left.get()
    }

    pub(crate) fn journal_mut(&mut self) -> &mut Journal {
        self.journal
    }

    fn writable(&self) -> Result<()> {
        if self.read_only {
            Err(Error::ReadOnly)
        } else {
            Ok(())
        }
    }

    // ── Who and when ────────────────────────────────────────────────────
    /// Who is making this call: an account, or the contract that called this one.
    pub fn caller(&self) -> Address {
        self.caller
    }

    /// This contract's own address. Its coins are the balance here.
    pub fn me(&self) -> Address {
        self.me
    }

    /// Who signed the transaction this call is part of. For logs and
    /// limits, never for permission checks: use `caller` for those.
    pub fn origin(&self) -> Address {
        self.origin
    }

    /// The chain slot this call runs in. Use it for deadlines and vesting.
    pub fn slot(&self) -> u64 {
        self.slot
    }

    /// Whether this call may not write, emit or move coins (a `view_call`).
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn gas_left(&self) -> u64 {
        self.gas_left.get()
    }

    /// Spends `cost` gas. Fails with `OutOfGas` (and leaves nothing) if there
    /// is not enough. The VM uses this to bill RISC-V instructions to the same
    /// budget as storage operations.
    pub fn consume_gas(&self, cost: u64) -> Result<()> {
        let left = self.gas_left.get();
        if cost > left {
            self.gas_left.set(0);
            return Err(Error::OutOfGas);
        }
        self.gas_left.set(left - cost);
        Ok(())
    }

    // ── Value: coins attached to this call ──────────────────────────────
    /// How much of `asset` came with this call (already in `me()`'s balance).
    pub fn value(&self, asset: Asset) -> Amount {
        self.value
            .iter()
            .filter(|(a, _)| *a == asset)
            .map(|(_, amount)| *amount)
            .sum()
    }

    /// Everything that came with this call.
    pub fn values(&self) -> &[(Asset, Amount)] {
        &self.value
    }

    /// Anyone's balance of `asset`, a contract's included, as of now in this
    /// transaction.
    pub fn balance(&self, who: Address, asset: Asset) -> Result<Amount> {
        self.consume_gas(gas::BALANCE)?;
        self.journal.balance(self.backend, who, asset)
    }

    /// Sends this contract's own coins to `to`.
    pub fn transfer(&mut self, to: Address, asset: Asset, amount: Amount) -> Result<()> {
        self.writable()?;
        self.consume_gas(gas::TRANSFER)?;
        let me = self.me;
        self.journal.transfer(self.backend, me, to, asset, amount)
    }

    // ── Other contracts ────────────────────────────────────────────────────
    /// Calls another contract with `input`, sending `value` from this contract's
    /// balance. Gives it up to `gas` (0: as much as allowed, which is 63/64 of
    /// what is left). Returns its output, or its error; either way this contract
    /// carries on, and nothing the failed call did is kept.
    pub fn call(
        &mut self,
        contract: Address,
        input: &[u8],
        gas: u64,
        value: &[(Asset, Amount)],
    ) -> Result<Vec<u8>> {
        if value.iter().any(|(_, amount)| *amount > 0) {
            self.writable()?;
        }
        self.invoke(contract, input, gas, value, self.read_only)
    }

    /// Calls another contract that may not change anything (Ethereum's
    /// STATICCALL). For asking questions of contracts you do not trust.
    pub fn view_call(&mut self, contract: Address, input: &[u8], gas: u64) -> Result<Vec<u8>> {
        self.invoke(contract, input, gas, &[], true)
    }

    fn invoke(
        &mut self,
        contract: Address,
        input: &[u8],
        gas_wanted: u64,
        value: &[(Asset, Amount)],
        read_only: bool,
    ) -> Result<Vec<u8>> {
        self.consume_gas(gas::CALL + gas::VALUE * value.len() as u64)?;
        let left = self.gas_left();
        let most = left - left / 64;
        let give = if gas_wanted == 0 {
            most
        } else {
            gas_wanted.min(most)
        };
        let outcome = world::execute(
            self.backend,
            self.journal,
            Call {
                to: contract,
                caller: self.me,
                origin: self.origin,
                value,
                gas_limit: give,
                slot: self.slot,
                read_only,
            },
            input,
        );
        self.consume_gas(outcome.gas_used)?;
        outcome.result
    }

    /// Makes a new contract running `code` (any code already on the chain),
    /// at an address only this contract, `salt` and the code decide (like
    /// CREATE2), runs its setup call `init` with `value` from this contract, and
    /// returns its address.
    pub fn deploy(
        &mut self,
        code: CodeHash,
        salt: u64,
        init: &[u8],
        gas: u64,
        value: &[(Asset, Amount)],
    ) -> Result<Address> {
        self.writable()?;
        self.consume_gas(gas::DEPLOY + gas::VALUE * value.len() as u64)?;
        let left = self.gas_left();
        let most = left - left / 64;
        let give = if gas == 0 { most } else { gas.min(most) };
        let outcome = world::create(
            self.backend,
            self.journal,
            Create {
                deployer: self.me,
                origin: self.origin,
                code,
                salt,
                value,
                gas_limit: give,
                slot: self.slot,
            },
            init,
        );
        self.consume_gas(outcome.gas_used)?;
        outcome.result
    }

    /// The code a contract runs, or `None` if no contract lives there.
    pub fn code_of(&self, contract: Address) -> Result<Option<CodeHash>> {
        self.consume_gas(gas::BALANCE)?;
        Ok(self.journal.code_of(self.backend, contract))
    }

    /// Lets other contracts call this one while it is already running (for
    /// callbacks). Off by default, which rules out reentrancy attacks; turn
    /// it on only if every function is safe to enter twice.
    pub fn allow_reentry(&mut self, allow: bool) -> Result<()> {
        if allow {
            self.set(&[REENTRY_LABEL], &[1])
        } else {
            self.delete(&[REENTRY_LABEL])
        }
    }

    // ── Cryptography ────────────────────────────────────────────────────
    pub fn hash(&self, kind: HashKind, data: &[u8]) -> Result<[u8; 32]> {
        self.consume_gas(gas::HASH + gas::HASH_PER_WORD * (data.len() as u64).div_ceil(32))?;
        self.backend.hash(kind, data).ok_or(Error::Unsupported)
    }

    /// Checks a post-quantum signature (the chain's wire format: scheme id,
    /// public key, signature) over `message`. Returns who signed it, or
    /// `None` if it is not valid. Use it for multisigs, signed vouchers and
    /// orders signed off the chain.
    ///
    /// The signature must have been made for THIS contract on THIS chain
    /// (`Wallet::sign_for_contract`): one made for another contract, or on
    /// another network or chain, is not valid here (QW-23).
    pub fn verify(&self, signature: &[u8], message: &[u8]) -> Result<Option<Address>> {
        let words = (message.len() as u64).div_ceil(32);
        self.consume_gas(
            self.backend
                .verify_gas(signature)
                .saturating_add(gas::HASH_PER_WORD * words),
        )?;
        self.backend.verify(signature, message, self.me())
    }

    // ── Raw bytes ───────────────────────────────────────────────────────
    pub fn get(&self, parts: &[&[u8]]) -> Result<Option<Vec<u8>>> {
        self.get_raw(&key(parts))
    }

    pub fn set(&mut self, parts: &[&[u8]], value: &[u8]) -> Result<()> {
        self.set_raw(key(parts), value)
    }

    pub fn delete(&mut self, parts: &[&[u8]]) -> Result<()> {
        self.delete_raw(key(parts))
    }

    // ── Raw keys (for the VM) ──────────────────────────────────────
    // A VM contract builds its keys itself (with `key()`, inside the guest)
    // and sends them across already encoded. These are the same three
    // operations as above, minus the key encoding, with the same gas and
    // the same limits. Contract code never needs them; use `get`/`set`/`delete`.
    pub fn get_raw(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.consume_gas(gas::READ)?;
        Ok(self.journal.get(self.backend, self.me, key))
    }

    pub fn set_raw(&mut self, key: Vec<u8>, value: &[u8]) -> Result<()> {
        self.writable()?;
        if value.len() > MAX_VALUE_LEN {
            return Err(Error::ValueTooLarge);
        }
        self.consume_gas(gas::WRITE + gas::WRITE_PER_BYTE * (key.len() + value.len()) as u64)?;
        let me = self.me;
        self.journal.put(me, key, Some(value.to_vec()));
        Ok(())
    }

    pub fn delete_raw(&mut self, key: Vec<u8>) -> Result<()> {
        self.writable()?;
        self.consume_gas(gas::DELETE)?;
        let me = self.me;
        self.journal.put(me, key, None);
        Ok(())
    }

    // ── Events ──────────────────────────────────────────────────────────
    ///
    /// Every event pays for its encoded bytes, whoever emits it (a native
    /// contract, `log`, or a VM contract's `EMIT`), and a transaction keeps
    /// at most `MAX_EVENTS_PER_TX` (QW-09).
    pub fn emit(&mut self, event: Event) -> Result<()> {
        self.writable()?;
        let bytes = event.encode().len() as u64;
        self.consume_gas(gas::EVENT.saturating_add(gas::WRITE_PER_BYTE.saturating_mul(bytes)))?;
        if self.events_so_far() >= MAX_EVENTS_PER_TX {
            return Err(Error::TooManyEvents);
        }
        self.emit_raw(event);
        Ok(())
    }

    /// A contract's own event: up to four 32-byte topics to search by, and
    /// some data. Explorers and the node's log search find it by topic.
    pub fn log(&mut self, topics: &[[u8; 32]], data: &[u8]) -> Result<()> {
        if topics.len() > MAX_TOPICS || data.len() > MAX_LOG_DATA {
            return Err(Error::BadInput);
        }
        // `emit` charges for the bytes.
        self.emit(Event::Log {
            topics: topics.to_vec(),
            data: data.to_vec(),
        })
    }
}
