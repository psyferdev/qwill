//! The ledger: coin balances and transaction numbers for every account.
//!
//! One native coin (QWL by default; see `settings.rs`) pays fees, rewards
//! validators and backs seat bonds. Each account holds a balance and one
//! transaction counter.
//!
//! Dev notes:
//! - **Zero is never stored.** An account with no coins and no history has no
//!   entry, same rule as contract storage. State stays as small as the activity.
//! - **Deterministic.** A `BTreeMap`, so every node that replays the same
//!   blocks ends with byte-identical state.
//! - **`nonce` is the transaction counter** that stops a signed transaction
//!   from being replayed: a transaction is valid only for the account's
//!   current nonce, and using it moves the nonce on by one.
//! - **Coins are created two ways:** at genesis (the initial supply), and by
//!   `mint` when `Chain` pays a slot's reward. `issued` is the running total,
//!   so supply is always auditable: balances plus seat bonds add up to it.
//! - **`Coin` has one variant.** The coin byte stays in transactions and the
//!   asset id stays in contract calls, so other assets can be added later
//!   without changing either format. Today any id but the native one is
//!   refused.
//! - `lock` and `unlock` move coins in and out of a seat bond without creating
//!   any. The bonds themselves are kept by `Seats`.

use crate::codec::{Put, Reader};
use crate::error::{Error, Result};
use qwill_contracts::Address;
use std::collections::BTreeMap;

/// A coin the chain itself keeps. Today there is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Coin {
    /// The native coin: fees, rewards, bonds.
    Native,
}

impl Coin {
    /// The byte used for this coin in a signed transaction. Never reuse one.
    pub const fn id(self) -> u8 {
        match self {
            Self::Native => 0,
        }
    }

    pub const fn from_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Native),
            _ => None,
        }
    }

    /// The contracts' name for this coin (`qwill_contracts::Asset`).
    pub const fn asset(self) -> qwill_contracts::Asset {
        qwill_contracts::Asset(self.id() as u64)
    }

    /// The coin a contract means by `asset`, if it is one of the chain's own.
    pub fn from_asset(asset: qwill_contracts::Asset) -> Option<Self> {
        u8::try_from(asset.0).ok().and_then(Self::from_id)
    }

    /// The ticker, like `QWL`.
    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Native => crate::settings::COIN_SYMBOL,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ledger {
    accounts: BTreeMap<Address, Account>,
    issued: u128,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Account {
    balance: u128,
    nonce: u64,
}

impl Ledger {
    /// State-root leaves (see `state.rs`): one per account with coins or a
    /// used transaction number, keyed by address, as balance (16 bytes) then
    /// nonce (8), big-endian. An all-zero account is left out, so whether one
    /// is stored or not never changes the root.
    pub(crate) fn state_leaves(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.accounts
            .iter()
            .filter(|(_, a)| **a != Account::default())
            .map(|(who, a)| {
                (
                    who.0.to_vec(),
                    [&a.balance.to_be_bytes()[..], &a.nonce.to_be_bytes()].concat(),
                )
            })
            .collect()
    }

    /// Coins held by `who` (not counting any locked in a seat bond).
    pub fn balance(&self, who: Address) -> u128 {
        self.accounts.get(&who).map_or(0, |a| a.balance)
    }

    /// Balance of `coin` held by `who`.
    pub fn balance_of(&self, coin: Coin, who: Address) -> u128 {
        match coin {
            Coin::Native => self.balance(who),
        }
    }

    /// The number the account's next transaction must carry.
    pub fn nonce(&self, who: Address) -> u64 {
        self.accounts.get(&who).map_or(0, |a| a.nonce)
    }

    /// Total coins ever created, including the ones locked in seat bonds.
    pub fn issued(&self) -> u128 {
        self.issued
    }

    /// Total of `coin` ever created.
    pub fn issued_of(&self, coin: Coin) -> u128 {
        match coin {
            Coin::Native => self.issued,
        }
    }

    /// Every account that holds some coins, richest first (ties by address,
    /// so the order is the same everywhere).
    pub fn holders(&self, coin: Coin) -> Vec<(Address, u128)> {
        let mut all: Vec<(Address, u128)> = self
            .accounts
            .keys()
            .map(|who| (*who, self.balance_of(coin, *who)))
            .filter(|(_, amount)| *amount > 0)
            .collect();
        all.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        all
    }

    /// Number of accounts with any state.
    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }

    /// Creates new coins in `who`'s account: genesis, and each slot's reward.
    pub fn mint(&mut self, who: Address, amount: u128) -> Result<()> {
        let issued = self.issued.checked_add(amount).ok_or(Error::Overflow)?;
        let mut account = self.get(who);
        account.balance = account.balance.checked_add(amount).ok_or(Error::Overflow)?;
        self.issued = issued;
        self.put(who, account);
        Ok(())
    }

    /// Creates new `coin` in `who`'s account.
    pub fn mint_coin(&mut self, coin: Coin, who: Address, amount: u128) -> Result<()> {
        match coin {
            Coin::Native => self.mint(who, amount),
        }
    }

    /// Takes coins out of the account into a bond. They still count in
    /// `issued`; `Seats` holds them until `unlock` gives them back. Nothing
    /// changes if it fails.
    pub fn lock(&mut self, who: Address, amount: u128) -> Result<()> {
        let mut account = self.get(who);
        if account.balance < amount {
            return Err(Error::InsufficientFunds {
                have: account.balance,
                need: amount,
            });
        }
        account.balance -= amount;
        self.put(who, account);
        Ok(())
    }

    /// Writes every account into a snapshot (`snapshot.rs`).
    pub(crate) fn snapshot_write(&self, mut put: Put) -> Put {
        put = put.u128(self.issued).u64(self.accounts.len() as u64);
        for (who, account) in &self.accounts {
            put = put.address(*who).u128(account.balance).u64(account.nonce);
        }
        put
    }

    /// Reads what `snapshot_write` wrote. Accounts must come in address
    /// order, once each.
    pub(crate) fn snapshot_read(reader: &mut Reader) -> Result<Self> {
        let issued = reader.u128("issued")?;
        let count = reader.u64("number of accounts")?;
        let mut accounts = BTreeMap::new();
        let mut last: Option<Address> = None;
        for _ in 0..count {
            let who = reader.address("account")?;
            if last.is_some_and(|l| l >= who) {
                return Err(Error::Malformed("accounts out of order"));
            }
            last = Some(who);
            let account = Account {
                balance: reader.u128("balance")?,
                nonce: reader.u64("nonce")?,
            };
            accounts.insert(who, account);
        }
        Ok(Self { accounts, issued })
    }

    /// Destroys coins that were locked in a bond (the burned part of a
    /// slash): they leave `issued`, and nobody's balance.
    pub fn retire(&mut self, amount: u128) -> Result<()> {
        self.issued = self.issued.checked_sub(amount).ok_or(Error::Overflow)?;
        Ok(())
    }

    /// Gives back coins that were locked in a bond.
    pub fn unlock(&mut self, who: Address, amount: u128) -> Result<()> {
        let mut account = self.get(who);
        account.balance = account.balance.checked_add(amount).ok_or(Error::Overflow)?;
        self.put(who, account);
        Ok(())
    }

    /// Moves coins. Nothing changes if it fails.
    pub fn transfer(&mut self, from: Address, to: Address, amount: u128) -> Result<()> {
        let mut source = self.get(from);
        if source.balance < amount {
            return Err(Error::InsufficientFunds {
                have: source.balance,
                need: amount,
            });
        }
        source.balance -= amount;
        self.put(from, source);

        // Read the target AFTER writing the source: when `from == to` the
        // account must end where it started, not gain a copy.
        let mut target = self.get(to);
        // Cannot overflow: `issued` is a u128 and checked every mint.
        target.balance += amount;
        self.put(to, target);
        Ok(())
    }

    /// Moves `coin`. Nothing changes if it fails.
    pub fn transfer_coin(
        &mut self,
        coin: Coin,
        from: Address,
        to: Address,
        amount: u128,
    ) -> Result<()> {
        match coin {
            Coin::Native => self.transfer(from, to, amount),
        }
    }

    /// Sets a balance a finished transaction's journal arrived at. Only for
    /// applying a journal (`contracts.rs`): the journal moves coins and never
    /// makes any, so the total stays what it was.
    pub(crate) fn set_coin(&mut self, coin: Coin, who: Address, amount: u128) {
        let Coin::Native = coin;
        let mut account = self.get(who);
        account.balance = amount;
        self.put(who, account);
    }

    /// Sets a balance, for the runtime (`runtime.rs`), which answers for
    /// conservation itself.
    pub(crate) fn set_balance(&mut self, who: Address, amount: u128) {
        let mut account = self.get(who);
        account.balance = amount;
        self.put(who, account);
    }

    /// Sets an account's next transaction number, for the runtime.
    pub(crate) fn set_nonce(&mut self, who: Address, nonce: u64) {
        let mut account = self.get(who);
        account.nonce = nonce;
        self.put(who, account);
    }

    /// Sets the total issued, for the runtime.
    pub(crate) fn set_issued(&mut self, amount: u128) {
        self.issued = amount;
    }

    /// Checks `nonce` is the account's next one and moves it on.
    pub fn use_nonce(&mut self, who: Address, nonce: u64) -> Result<()> {
        let mut account = self.get(who);
        if nonce != account.nonce {
            return Err(Error::BadNonce {
                expected: account.nonce,
                got: nonce,
            });
        }
        account.nonce += 1;
        self.put(who, account);
        Ok(())
    }

    fn get(&self, who: Address) -> Account {
        self.accounts.get(&who).copied().unwrap_or_default()
    }

    fn put(&mut self, who: Address, account: Account) {
        if account == Account::default() {
            self.accounts.remove(&who);
        } else {
            self.accounts.insert(who, account);
        }
    }
}
