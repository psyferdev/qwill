//! Where the explorer keeps every block and transaction: a SQLite file next
//! to the journal (`DIR/explorer.db` with `--data`), or memory without one.
//!
//! Dev notes:
//! - **It is a cache.** The journal is the record; this index is rebuilt from
//!   it each time the node starts (`Index::open` throws an old file away). A
//!   replay gives every block and transaction the same id it had (QW-34), so
//!   links into the explorer keep working across restarts.
//! - **No cap.** Every block and transaction is kept, on disk; the node's
//!   memory does not grow with the chain's history.
//! - **Writes are batched.** `begin` / `commit` wrap a whole journal replay in
//!   one SQLite transaction; a live slot is one transaction of its own. The
//!   file is rebuilt on a crash, so it is not synced to disk (`synchronous =
//!   OFF`).
//! - **The encoding is private to this file.** Transactions are stored as a
//!   compact binary form of `TxReport` (see `encode_report`). It is not a
//!   format anything else reads, and the file never outlives a restart, so it
//!   can change freely.
//! - **Amounts.** QWL amounts (fees, rewards) are SQLite integers, so they
//!   can be summed in SQL: the whole supply is 10^14 smallest units, far below
//!   2^63. Token amounts can be anything up to 2^128, so they are 16-byte
//!   big-endian blobs: added up in Rust, and since big-endian blobs sort like
//!   the numbers they hold, `ORDER BY balance DESC` still ranks holders.
//! - **Tokens are found by their events**, as on any explorer: a contract
//!   that emits `Transfer` is a token, and its balances, holders and supply
//!   are what those events add up to. The name, symbol and decimals are read
//!   from the contract when it is first seen (see `Explorer::record`).

use qwill_chain::{Coin, Finalized, Hash, Reward, TxKind, TxOutcome, TxReport};
use qwill_contracts::{Address, Asset, Event, Frame, FrameKind, ADDRESS_LEN};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

#[path = "index_nfts.rs"]
mod nfts;
pub use nfts::{CollectionRec, ItemRec, NftTransferRec, KIND_EDITIONS, KIND_NFT};

/// The index file inside `--data`.
pub const FILE: &str = "explorer.db";

const SCHEMA: &str = "
CREATE TABLE blocks (
    slot        INTEGER PRIMARY KEY,
    hash        BLOB NOT NULL UNIQUE,
    parent      BLOB NOT NULL,
    proposer    BLOB NOT NULL,
    time_ms     INTEGER NOT NULL,
    seen_ms     INTEGER NOT NULL,
    state_root  BLOB NOT NULL,
    validators  INTEGER NOT NULL,
    quorum      INTEGER NOT NULL,
    bad_votes   INTEGER NOT NULL,
    first_seq   INTEGER NOT NULL,
    tx_count    INTEGER NOT NULL,
    gas         INTEGER NOT NULL,
    fees        INTEGER NOT NULL,
    base_fee    INTEGER NOT NULL,
    minted      INTEGER NOT NULL,
    extra       BLOB NOT NULL
);
CREATE INDEX blocks_by_proposer ON blocks (proposer, slot);
CREATE TABLE skips (
    slot     INTEGER PRIMARY KEY,
    leader   BLOB,
    reason   TEXT NOT NULL,
    seen_ms  INTEGER NOT NULL
);
CREATE INDEX skips_by_leader ON skips (leader, slot);
CREATE TABLE rewards (
    who     BLOB NOT NULL,
    slot    INTEGER NOT NULL,
    points  INTEGER NOT NULL,
    amount  INTEGER NOT NULL,
    fees    INTEGER NOT NULL,
    PRIMARY KEY (who, slot)
) WITHOUT ROWID;
CREATE TABLE tokens (
    address    BLOB PRIMARY KEY,
    name       TEXT,
    symbol     TEXT,
    decimals   INTEGER,
    supply     BLOB NOT NULL,
    holders    INTEGER NOT NULL,
    transfers  INTEGER NOT NULL,
    first_seq  INTEGER NOT NULL,
    creator    BLOB
) WITHOUT ROWID;
CREATE INDEX tokens_by_symbol ON tokens (symbol COLLATE NOCASE);
CREATE TABLE token_balances (
    token    BLOB NOT NULL,
    holder   BLOB NOT NULL,
    balance  BLOB NOT NULL,
    PRIMARY KEY (token, holder)
) WITHOUT ROWID;
CREATE INDEX token_balances_by_holder ON token_balances (holder);
CREATE INDEX token_balances_by_size ON token_balances (token, balance);
CREATE TABLE token_transfers (
    seq       INTEGER NOT NULL,
    idx       INTEGER NOT NULL,
    token     BLOB NOT NULL,
    sender    BLOB NOT NULL,
    receiver  BLOB NOT NULL,
    amount    BLOB NOT NULL,
    PRIMARY KEY (seq, idx)
) WITHOUT ROWID;
CREATE INDEX token_transfers_by_token ON token_transfers (token, seq);
CREATE TABLE calls (
    seq       INTEGER NOT NULL,
    idx       INTEGER NOT NULL,
    depth     INTEGER NOT NULL,
    sender    BLOB NOT NULL,
    receiver  BLOB NOT NULL,
    PRIMARY KEY (seq, idx)
) WITHOUT ROWID;
CREATE INDEX calls_by_sender ON calls (sender, seq);
CREATE INDEX calls_by_receiver ON calls (receiver, seq);
CREATE INDEX token_transfers_by_sender ON token_transfers (sender, seq);
CREATE INDEX token_transfers_by_receiver ON token_transfers (receiver, seq);
CREATE TABLE txs (
    seq      INTEGER PRIMARY KEY,
    id       BLOB NOT NULL UNIQUE,
    slot     INTEGER NOT NULL,
    idx      INTEGER NOT NULL,
    time_ms  INTEGER NOT NULL,
    seen_ms  INTEGER NOT NULL,
    report   BLOB NOT NULL
);
CREATE TABLE address_txs (
    address  BLOB NOT NULL,
    seq      INTEGER NOT NULL,
    PRIMARY KEY (address, seq)
) WITHOUT ROWID;
CREATE TABLE logs (
    seq       INTEGER NOT NULL,
    idx       INTEGER NOT NULL,
    contract  BLOB NOT NULL,
    topic0    BLOB,
    PRIMARY KEY (seq, idx)
) WITHOUT ROWID;
CREATE INDEX logs_by_contract ON logs (contract, seq);
CREATE TABLE slashes (
    seq           INTEGER NOT NULL,
    who           BLOB NOT NULL,
    slot          INTEGER NOT NULL,
    offense_slot  INTEGER NOT NULL,
    correlated    INTEGER NOT NULL,
    amount        INTEGER NOT NULL,
    paid          INTEGER NOT NULL,
    PRIMARY KEY (seq, who, correlated)
) WITHOUT ROWID;
CREATE INDEX slashes_by_who ON slashes (who, seq);
CREATE TABLE meta (
    key    TEXT PRIMARY KEY,
    value  BLOB NOT NULL
) WITHOUT ROWID;
CREATE INDEX logs_by_topic ON logs (topic0, seq);
";

/// Names this version's schema, so a saved index from another one is not
/// taken for this one's.
fn schema_id() -> Hash {
    qwill_chain::shake::<32>(
        "qwill/explorer/schema/v1",
        &[SCHEMA.as_bytes(), nfts::SCHEMA.as_bytes()],
    )
}

// ── What a lookup gives back ────────────────────────────────────────────
pub struct BlockRec {
    pub slot: u64,
    pub hash: Hash,
    pub parent: Hash,
    pub proposer: Address,
    /// The block's own time (its proposer's clock), milliseconds since 1970.
    pub time_ms: u64,
    /// When this node played the slot.
    pub seen_ms: u64,
    pub validators: usize,
    pub quorum: usize,
    pub voters: Vec<Address>,
    pub absent: Vec<Address>,
    pub bad_votes: usize,
    pub first_seq: u64,
    pub tx_count: usize,
    pub gas: u64,
    pub fees: u128,
    /// The base fee per gas the block charged (smallest units).
    pub base_fee: u128,
    pub rewards: Vec<Reward>,
    pub released: Vec<(Address, u128)>,
    /// The chain's state root before this block (the block names it).
    pub state_root: Hash,
}

pub struct TxRec {
    pub seq: u64,
    pub slot: u64,
    pub index: usize,
    pub time_ms: u64,
    pub seen_ms: u64,
    pub report: TxReport,
}

/// A token, as its `Transfer` events describe it.
pub struct TokenRec {
    pub address: Address,
    pub name: Option<String>,
    pub symbol: Option<String>,
    pub decimals: Option<u8>,
    pub supply: u128,
    pub holders: u64,
    pub transfers: u64,
    pub first_seq: u64,
    pub creator: Option<Address>,
}

/// One token `Transfer` event, with where it happened.
pub struct TransferRec {
    pub seq: u64,
    pub index: usize,
    pub token: Address,
    pub from: Address,
    pub to: Address,
    pub amount: u128,
    pub slot: u64,
    pub time_ms: u64,
    pub tx: Hash,
}

/// A slot where no block became final.
/// A seat losing part of its bond: for double voting, or the rest of it
/// because too many were caught together (`correlated`).
pub struct SlashRec {
    pub seq: u64,
    pub who: Address,
    pub slot: u64,
    pub offense_slot: u64,
    pub correlated: bool,
    pub amount: u128,
    /// The part paid to the block's proposer (0 for a correlated slash).
    pub paid: u128,
    pub tx: Hash,
}

pub struct SkipRec {
    pub slot: u64,
    pub leader: Option<Address>,
    pub reason: String,
    pub seen_ms: u64,
}

/// One validator's reward in one slot.
pub struct RewardRec {
    pub slot: u64,
    pub points: u64,
    pub amount: u128,
    pub fees: u128,
}

/// What an epoch's blocks add up to.
pub struct EpochRec {
    pub epoch: u64,
    pub blocks: u64,
    pub skipped: u64,
    pub txs: u64,
    pub fees: u128,
    pub minted: u128,
    pub first_ms: u64,
    pub last_ms: u64,
}

/// What one stretch of time (an hour, a day) added up to.
#[derive(Default, Clone)]
pub struct BucketRec {
    pub blocks: u64,
    pub skipped: u64,
    pub txs: u64,
    pub fees: u128,
    pub minted: u128,
    pub gas: u64,
    /// Accounts a transaction was about.
    pub active: u64,
    /// Accounts seen for the first time.
    pub new_accounts: u64,
    pub token_transfers: u64,
    pub new_tokens: u64,
}

/// One `Log` event found by `Index::logs`.
pub struct LogHit {
    pub seq: u64,
    pub index: usize,
}

pub struct Index {
    db: Connection,
    blocks: u64,
    oldest: Option<u64>,
    /// Inside `begin` .. `commit`: slots are not committed one by one.
    batching: bool,
}

type Sql<T> = rusqlite::Result<T>;

impl Index {
    /// A fresh index: `dir/explorer.db` (any old one is thrown away; the
    /// journal replay fills it again), or memory when `dir` is `None`.
    pub fn open(dir: Option<&Path>) -> Result<Self, String> {
        let db = match dir {
            Some(dir) => {
                let path = dir.join(FILE);
                for old in [
                    path.clone(),
                    dir.join(format!("{FILE}-wal")),
                    dir.join(format!("{FILE}-shm")),
                ] {
                    match std::fs::remove_file(&old) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(format!("could not clear {}: {e}", old.display())),
                    }
                }
                Connection::open(&path)
                    .map_err(|e| format!("could not open {}: {e}", path.display()))?
            }
            None => Connection::open_in_memory().map_err(|e| e.to_string())?,
        };
        db.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF; PRAGMA temp_store = MEMORY;",
        )
        .and_then(|()| db.execute_batch(SCHEMA))
        .and_then(|()| db.execute_batch(nfts::SCHEMA))
        .and_then(|()| {
            db.execute(
                "INSERT INTO meta (key, value) VALUES ('schema', ?1)",
                params![&schema_id()[..]],
            )
            .map(|_| ())
        })
        .map_err(|e| format!("could not set up the explorer index: {e}"))?;
        Ok(Self {
            db,
            blocks: 0,
            oldest: None,
            batching: false,
        })
    }

    /// Copies the index, as it stands, to `to` (which must not exist),
    /// marked as the index of the chain before `slot`. For snapshots.
    pub fn save_copy(&mut self, to: &Path, slot: u64) -> Result<(), String> {
        if self.batching {
            return Err("the index is in the middle of a batch".into());
        }
        let path = to
            .to_str()
            .ok_or_else(|| format!("{} is not a path SQLite can take", to.display()))?;
        self.db
            .execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('slot', ?1)",
                params![int(slot)],
            )
            .and_then(|_| self.db.execute("VACUUM INTO ?1", params![path]))
            .map(|_| ())
            .map_err(|e| format!("could not copy the explorer index: {e}"))
    }

    /// Opens `dir/explorer.db` as a copy of `from` (a `save_copy`), if
    /// `from` was made by this version for the chain before `slot`.
    pub fn open_copy(dir: &Path, from: &Path, slot: u64) -> Result<Self, String> {
        let path = dir.join(FILE);
        for old in [
            path.clone(),
            dir.join(format!("{FILE}-wal")),
            dir.join(format!("{FILE}-shm")),
        ] {
            match std::fs::remove_file(&old) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("could not clear {}: {e}", old.display())),
            }
        }
        std::fs::copy(from, &path)
            .map_err(|e| format!("could not copy {}: {e}", from.display()))?;
        let db = Connection::open(&path)
            .map_err(|e| format!("could not open {}: {e}", path.display()))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = OFF; PRAGMA temp_store = MEMORY;",
        )
        .map_err(|e| e.to_string())?;
        let meta = |key: &str| -> Option<Vec<u8>> {
            db.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get::<_, rusqlite::types::Value>(0)
            })
            .ok()
            .map(|v| match v {
                rusqlite::types::Value::Blob(b) => b,
                rusqlite::types::Value::Integer(i) => i.to_be_bytes().to_vec(),
                _ => Vec::new(),
            })
        };
        if meta("schema").as_deref() != Some(&schema_id()[..]) {
            return Err("the saved index was made by another version".into());
        }
        if meta("slot") != Some(int(slot).to_be_bytes().to_vec()) {
            return Err("the saved index is not from the same slot as the snapshot".into());
        }
        let (blocks, oldest): (i64, Option<i64>) = db
            .query_row("SELECT count(*), min(slot) FROM blocks", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            db,
            blocks: blocks as u64,
            oldest: oldest.map(|s| s as u64),
            batching: false,
        })
    }

    /// An index in memory. Opening one only fails when memory runs out.
    pub fn in_memory() -> Self {
        Self::open(None).expect("an in-memory SQLite database")
    }

    /// Starts one transaction for many slots (a journal replay).
    pub fn begin(&mut self) {
        if !self.batching && self.db.execute_batch("BEGIN").is_ok() {
            self.batching = true;
        }
    }

    /// Ends what `begin` started.
    pub fn commit(&mut self) {
        if std::mem::take(&mut self.batching) {
            if let Err(e) = self.db.execute_batch("COMMIT") {
                eprintln!("qwill: the explorer index could not save a batch: {e}");
            }
        }
    }

    pub fn blocks(&self) -> u64 {
        self.blocks
    }

    pub fn oldest(&self) -> Option<u64> {
        self.oldest
    }

    // ── Writing ─────────────────────────────────────────────────────────
    /// Adds a final block and its transactions, numbered from `first_seq`.
    /// `involved` names the accounts each transaction is about. Returns the
    /// tokens and NFT collections seen for the first time (for
    /// `set_token_metadata` and `set_collection_metadata`).
    pub fn add_block(
        &mut self,
        slot: u64,
        validators: usize,
        done: &Finalized,
        first_seq: u64,
        seen_ms: u64,
        involved: impl Fn(&TxReport) -> Vec<Address>,
    ) -> Vec<Address> {
        let result = self.in_transaction(|index| {
            index.write_block(slot, validators, done, first_seq, seen_ms, &involved)
        });
        match result {
            Ok(new_tokens) => {
                self.blocks += 1;
                self.oldest.get_or_insert(slot);
                new_tokens
            }
            Err(e) => {
                eprintln!("qwill: the explorer index could not record slot {slot}: {e}");
                Vec::new()
            }
        }
    }

    /// Notes a slot that ended without a final block.
    pub fn add_skip(&mut self, slot: u64, leader: Option<Address>, reason: &str, seen_ms: u64) {
        let result = self.in_transaction(|index| {
            index
                .db
                .prepare_cached(
                    "INSERT OR REPLACE INTO skips (slot, leader, reason, seen_ms) VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![
                    int(slot),
                    leader.map(|l| l.0.to_vec()),
                    reason,
                    int(seen_ms)
                ])
                .map(|_| ())
        });
        if let Err(e) = result {
            eprintln!("qwill: the explorer index could not record skipped slot {slot}: {e}");
        }
    }

    /// Stores what a token says it is (`None`: it would not say).
    pub fn set_token_metadata(&mut self, token: Address, metadata: Option<(String, String, u8)>) {
        let Some((name, symbol, decimals)) = metadata else {
            return;
        };
        let result = self.in_transaction(|index| {
            index
                .db
                .prepare_cached(
                    "UPDATE tokens SET name = ?2, symbol = ?3, decimals = ?4 WHERE address = ?1",
                )?
                .execute(params![&token.0[..], name, symbol, i64::from(decimals)])
                .map(|_| ())
        });
        if let Err(e) = result {
            eprintln!("qwill: the explorer index could not label token {token}: {e}");
        }
    }

    /// Runs `write` in a transaction of its own, unless a batch is open.
    fn in_transaction<T>(&mut self, write: impl FnOnce(&Self) -> Sql<T>) -> Sql<T> {
        if self.batching {
            return write(self);
        }
        self.db.execute_batch("BEGIN")?;
        match write(self) {
            Ok(value) => self.db.execute_batch("COMMIT").map(|()| value),
            Err(e) => {
                let _ = self.db.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    fn write_block(
        &self,
        slot: u64,
        validators: usize,
        done: &Finalized,
        first_seq: u64,
        seen_ms: u64,
        involved: &impl Fn(&TxReport) -> Vec<Address>,
    ) -> Sql<Vec<Address>> {
        let minted: u128 = done.rewards.iter().map(|r| r.amount).sum();
        self.db
            .prepare_cached(
                "INSERT INTO blocks (slot, hash, parent, proposer, time_ms, seen_ms, validators,
                 quorum, bad_votes, first_seq, tx_count, gas, fees, minted, extra, state_root,
                 base_fee)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            )?
            .execute(params![
                int(slot),
                &done.block[..],
                &done.parent[..],
                &done.proposer.0[..],
                int(done.time_ms),
                int(seen_ms),
                validators as i64,
                done.quorum as i64,
                done.bad_votes as i64,
                int(first_seq),
                done.txs.len() as i64,
                int(done.gas_used),
                coins(done.fees),
                coins(minted),
                encode_extra(done),
                &done.state_root[..],
                coins(done.base_fee),
            ])?;
        let mut add_reward = self.db.prepare_cached(
            "INSERT OR REPLACE INTO rewards (who, slot, points, amount, fees) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        // A block pays its parent's slot (`chain::Pending`).
        let paid_slot = done.paid_slot.unwrap_or(slot);
        for r in &done.rewards {
            add_reward.execute(params![
                &r.who.0[..],
                int(paid_slot),
                int(r.points),
                coins(r.amount),
                coins(r.fees)
            ])?;
        }
        let mut new_tokens = Vec::new();
        // Nested calls only: a transaction's own call is the transaction.
        let mut add_call = self.db.prepare_cached(
            "INSERT OR REPLACE INTO calls (seq, idx, depth, sender, receiver) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for (index, tx) in done.txs.iter().enumerate() {
            let seq = first_seq + index as u64;
            for (i, frame) in tx.calls.iter().enumerate().filter(|(_, f)| f.depth > 0) {
                add_call.execute(params![
                    int(seq),
                    i as i64,
                    i64::from(frame.depth),
                    &frame.from.0[..],
                    &frame.to.0[..]
                ])?;
            }
        }
        let mut add_tx = self.db.prepare_cached(
            "INSERT INTO txs (seq, id, slot, idx, time_ms, seen_ms, report)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        let mut add_address = self
            .db
            .prepare_cached("INSERT OR IGNORE INTO address_txs (address, seq) VALUES (?1, ?2)")?;
        let mut add_log = self.db.prepare_cached(
            "INSERT INTO logs (seq, idx, contract, topic0) VALUES (?1, ?2, ?3, ?4)",
        )?;
        let mut add_slash = self.db.prepare_cached(
            "INSERT OR REPLACE INTO slashes (seq, who, slot, offense_slot, correlated, amount, paid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for (index, tx) in done.txs.iter().enumerate() {
            let seq = first_seq + index as u64;
            if let (
                TxKind::Evidence { slot: offense, .. },
                TxOutcome::Slashed {
                    offender,
                    taken,
                    paid,
                    correlated,
                    ..
                },
            ) = (&tx.kind, &tx.outcome)
            {
                add_slash.execute(params![
                    int(seq),
                    &offender.0[..],
                    int(slot),
                    int(*offense),
                    0,
                    coins(*taken),
                    coins(*paid)
                ])?;
                for (who, amount) in correlated {
                    add_slash.execute(params![
                        int(seq),
                        &who.0[..],
                        int(slot),
                        int(*offense),
                        1,
                        coins(*amount),
                        0
                    ])?;
                }
            }
            add_tx.execute(params![
                int(seq),
                &tx.id[..],
                int(slot),
                index as i64,
                int(done.time_ms),
                int(seen_ms),
                encode_report(tx),
            ])?;
            for who in involved(tx) {
                add_address.execute(params![&who.0[..], int(seq)])?;
            }
            if let Some((events, emitters)) = events_of(&tx.outcome) {
                for (i, (event, emitter)) in events.iter().zip(emitters).enumerate() {
                    match event {
                        Event::Log { topics, .. } => {
                            add_log.execute(params![
                                int(seq),
                                i as i64,
                                &emitter.0[..],
                                topics.first().map(|t| &t[..]),
                            ])?;
                        }
                        Event::Transfer { from, to, amount }
                            if self.token_transfer(
                                seq, i, *emitter, *from, *to, *amount, tx.sender,
                            )? =>
                        {
                            new_tokens.push(*emitter);
                        }
                        Event::NftTransfer { .. }
                        | Event::EditionTransfer { .. }
                        | Event::UriSet { .. }
                            if self.nft_event(seq, i, *emitter, event, tx.sender)? =>
                        {
                            new_tokens.push(*emitter);
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(new_tokens)
    }

    /// Records one token `Transfer` and moves the balances it describes.
    /// Returns whether the token is new.
    #[allow(clippy::too_many_arguments)]
    fn token_transfer(
        &self,
        seq: u64,
        index: usize,
        token: Address,
        from: Address,
        to: Address,
        amount: u128,
        sender: Option<Address>,
    ) -> Sql<bool> {
        let new = self
            .db
            .prepare_cached(
                "INSERT OR IGNORE INTO tokens (address, supply, holders, transfers, first_seq, creator)
                 VALUES (?1, ?2, 0, 0, ?3, ?4)",
            )?
            .execute(params![
                &token.0[..],
                &0u128.to_be_bytes()[..],
                int(seq),
                sender.map(|s| s.0.to_vec())
            ])?
            == 1;
        self.db
            .prepare_cached(
                "INSERT OR REPLACE INTO token_transfers (seq, idx, token, sender, receiver, amount)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                int(seq),
                index as i64,
                &token.0[..],
                &from.0[..],
                &to.0[..],
                &amount.to_be_bytes()[..]
            ])?;
        // A contract's events are its own word: they are added up as given,
        // saturating rather than failing on a token whose events do not.
        let mut holders: i64 = 0;
        if !from.is_zero() {
            let had = self.token_balance(token, from)?;
            let left = had.saturating_sub(amount);
            holders -= i64::from(had > 0 && left == 0);
            self.set_token_balance(token, from, left)?;
        }
        if !to.is_zero() {
            let had = self.token_balance(token, to)?;
            holders += i64::from(had == 0 && amount > 0);
            self.set_token_balance(token, to, had.saturating_add(amount))?;
        }
        let supply = self.token(token).map_or(0, |t| t.supply);
        let supply = match (from.is_zero(), to.is_zero()) {
            (true, false) => supply.saturating_add(amount),
            (false, true) => supply.saturating_sub(amount),
            _ => supply,
        };
        self.db
            .prepare_cached(
                "UPDATE tokens SET supply = ?2, holders = max(0, holders + ?3), transfers = transfers + 1
                 WHERE address = ?1",
            )?
            .execute(params![&token.0[..], &supply.to_be_bytes()[..], holders])?;
        Ok(new)
    }

    fn token_balance(&self, token: Address, holder: Address) -> Sql<u128> {
        let found: Option<Vec<u8>> = self
            .db
            .prepare_cached("SELECT balance FROM token_balances WHERE token = ?1 AND holder = ?2")?
            .query_row(params![&token.0[..], &holder.0[..]], |r| r.get(0))
            .optional()?;
        Ok(found.map_or(0, |b| amount_of(&b)))
    }

    fn set_token_balance(&self, token: Address, holder: Address, balance: u128) -> Sql<()> {
        if balance == 0 {
            self.db
                .prepare_cached("DELETE FROM token_balances WHERE token = ?1 AND holder = ?2")?
                .execute(params![&token.0[..], &holder.0[..]])?;
        } else {
            self.db
                .prepare_cached(
                    "INSERT OR REPLACE INTO token_balances (token, holder, balance) VALUES (?1, ?2, ?3)",
                )?
                .execute(params![&token.0[..], &holder.0[..], &balance.to_be_bytes()[..]])?;
        }
        Ok(())
    }

    // ── Reading ─────────────────────────────────────────────────────────
    pub fn block_at(&self, slot: u64) -> Option<BlockRec> {
        self.one_block("WHERE slot = ?1", params![int(slot)])
    }

    pub fn block_by_hash(&self, hash: &Hash) -> Option<BlockRec> {
        self.one_block("WHERE hash = ?1", params![&hash[..]])
    }

    /// The nearest recorded block before / after `slot`.
    pub fn prev_slot(&self, slot: u64) -> Option<u64> {
        self.slot_query("SELECT max(slot) FROM blocks WHERE slot < ?1", slot)
    }

    pub fn next_slot(&self, slot: u64) -> Option<u64> {
        self.slot_query("SELECT min(slot) FROM blocks WHERE slot > ?1", slot)
    }

    fn slot_query(&self, sql: &str, slot: u64) -> Option<u64> {
        self.db
            .prepare_cached(sql)
            .and_then(|mut s| s.query_row(params![int(slot)], |r| r.get::<_, Option<i64>>(0)))
            .ok()
            .flatten()
            .map(|s| s as u64)
    }

    /// Up to `limit` blocks before `before`, newest first.
    pub fn blocks_before(&self, before: u64, limit: usize) -> Vec<BlockRec> {
        self.many_blocks(
            "WHERE slot < ?1 ORDER BY slot DESC LIMIT ?2",
            params![int(before), limit as i64],
        )
    }

    pub fn tx_by_id(&self, id: &Hash) -> Option<TxRec> {
        self.many_txs(
            "SELECT seq, slot, idx, time_ms, seen_ms, report FROM txs WHERE id = ?1",
            params![&id[..]],
        )
        .pop()
    }

    pub fn tx(&self, seq: u64) -> Option<TxRec> {
        self.many_txs(
            "SELECT seq, slot, idx, time_ms, seen_ms, report FROM txs WHERE seq = ?1",
            params![int(seq)],
        )
        .pop()
    }

    /// A block's transactions, in order.
    pub fn txs_of(&self, block: &BlockRec) -> Vec<TxRec> {
        self.many_txs(
            "SELECT seq, slot, idx, time_ms, seen_ms, report FROM txs
             WHERE seq >= ?1 AND seq < ?2 ORDER BY seq",
            params![
                int(block.first_seq),
                int(block.first_seq + block.tx_count as u64)
            ],
        )
    }

    /// Up to `limit` transactions numbered below `before`, newest first;
    /// only `address`'s when one is given.
    pub fn txs_before(&self, before: u64, limit: usize, address: Option<Address>) -> Vec<TxRec> {
        match address {
            Some(who) => self.many_txs(
                "SELECT t.seq, t.slot, t.idx, t.time_ms, t.seen_ms, t.report
                 FROM address_txs a JOIN txs t ON t.seq = a.seq
                 WHERE a.address = ?1 AND a.seq < ?2 ORDER BY a.seq DESC LIMIT ?3",
                params![&who.0[..], int(before), limit as i64],
            ),
            None => self.many_txs(
                "SELECT seq, slot, idx, time_ms, seen_ms, report FROM txs
                 WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2",
                params![int(before), limit as i64],
            ),
        }
    }

    /// How many transactions are about `address`.
    pub fn tx_count_of(&self, address: Address) -> u64 {
        self.db
            .prepare_cached("SELECT count(*) FROM address_txs WHERE address = ?1")
            .and_then(|mut s| s.query_row(params![&address.0[..]], |r| r.get::<_, i64>(0)))
            .map_or(0, |n| n as u64)
    }

    /// `Log` events numbered below `before`, newest first, from `contract`
    /// and with first topic `topic` when given.
    pub fn logs(
        &self,
        before: u64,
        limit: usize,
        contract: Option<Address>,
        topic: Option<[u8; 32]>,
    ) -> Vec<LogHit> {
        let mut sql = String::from("SELECT seq, idx FROM logs WHERE seq < ?1");
        if contract.is_some() {
            sql.push_str(" AND contract = ?3");
        }
        if topic.is_some() {
            sql.push_str(" AND topic0 = ?4");
        }
        sql.push_str(" ORDER BY seq DESC, idx ASC LIMIT ?2");
        let contract = contract.map(|c| c.0.to_vec());
        let topic = topic.map(|t| t.to_vec());
        let run = || -> Sql<Vec<LogHit>> {
            let mut statement = self.db.prepare_cached(&sql)?;
            let mut args: Vec<&dyn rusqlite::ToSql> = Vec::new();
            let before = int(before);
            let limit = limit as i64;
            args.push(&before);
            args.push(&limit);
            if let Some(c) = &contract {
                args.push(c);
            } else if topic.is_some() {
                // Keep ?4 in its place.
                args.push(&rusqlite::types::Null);
            }
            if let Some(t) = &topic {
                args.push(t);
            }
            let rows = statement.query_map(args.as_slice(), |r| {
                Ok(LogHit {
                    seq: r.get::<_, i64>(0)? as u64,
                    index: r.get::<_, i64>(1)? as usize,
                })
            })?;
            rows.collect()
        };
        run().unwrap_or_default()
    }

    // ── Validators ──────────────────────────────────────────────────────
    /// Blocks `proposer` made, below `before`, newest first.
    pub fn blocks_by(&self, proposer: Address, before: u64, limit: usize) -> Vec<BlockRec> {
        self.many_blocks(
            "WHERE proposer = ?1 AND slot < ?2 ORDER BY slot DESC LIMIT ?3",
            params![&proposer.0[..], int(before), limit as i64],
        )
    }

    /// The last block `proposer` made.
    pub fn last_block_by(&self, proposer: Address) -> Option<u64> {
        self.db
            .prepare_cached("SELECT max(slot) FROM blocks WHERE proposer = ?1")
            .and_then(|mut s| s.query_row(params![&proposer.0[..]], |r| r.get::<_, Option<i64>>(0)))
            .ok()
            .flatten()
            .map(|s| s as u64)
    }

    /// Slots without a final block, below `before`, newest first; only
    /// those `leader` led when given.
    pub fn skips(&self, leader: Option<Address>, before: u64, limit: usize) -> Vec<SkipRec> {
        let row = |r: &rusqlite::Row| {
            let leader: Option<Vec<u8>> = r.get(1)?;
            Ok(SkipRec {
                slot: r.get::<_, i64>(0)? as u64,
                leader: leader.and_then(|l| Address::from_slice(&l)),
                reason: r.get(2)?,
                seen_ms: r.get::<_, i64>(3)? as u64,
            })
        };
        let run = || -> Sql<Vec<SkipRec>> {
            match leader {
                Some(who) => self
                    .db
                    .prepare_cached(
                        "SELECT slot, leader, reason, seen_ms FROM skips
                         WHERE leader = ?1 AND slot < ?2 ORDER BY slot DESC LIMIT ?3",
                    )?
                    .query_map(params![&who.0[..], int(before), limit as i64], row)?
                    .collect(),
                None => self
                    .db
                    .prepare_cached(
                        "SELECT slot, leader, reason, seen_ms FROM skips
                         WHERE slot < ?1 ORDER BY slot DESC LIMIT ?2",
                    )?
                    .query_map(params![int(before), limit as i64], row)?
                    .collect(),
            }
        };
        run().unwrap_or_default()
    }

    /// Slashes below transaction `before` (a `seq`), newest first; only
    /// `who`'s, if given.
    pub fn slashes(&self, who: Option<Address>, before: u64, limit: usize) -> Vec<SlashRec> {
        let row = |r: &rusqlite::Row| {
            let who: Vec<u8> = r.get(1)?;
            let tx: Vec<u8> = r.get(7)?;
            Ok(SlashRec {
                seq: r.get::<_, i64>(0)? as u64,
                who: Address::from_slice(&who).unwrap_or(Address([0; ADDRESS_LEN])),
                slot: r.get::<_, i64>(2)? as u64,
                offense_slot: r.get::<_, i64>(3)? as u64,
                correlated: r.get::<_, i64>(4)? != 0,
                amount: r.get::<_, i64>(5)? as u128,
                paid: r.get::<_, i64>(6)? as u128,
                tx: tx.try_into().unwrap_or_default(),
            })
        };
        let run = || -> Sql<Vec<SlashRec>> {
            let sql =
                "SELECT s.seq, s.who, s.slot, s.offense_slot, s.correlated, s.amount, s.paid, t.id
                       FROM slashes s JOIN txs t ON t.seq = s.seq
                       WHERE (?1 IS NULL OR s.who = ?1) AND s.seq < ?2
                       ORDER BY s.seq DESC, s.correlated, s.who LIMIT ?3";
            self.db
                .prepare_cached(sql)?
                .query_map(
                    params![who.map(|w| w.0.to_vec()), int(before), limit as i64],
                    row,
                )?
                .collect()
        };
        run().unwrap_or_default()
    }

    /// `who`'s rewards below slot `before`, newest first.
    pub fn rewards_of(&self, who: Address, before: u64, limit: usize) -> Vec<RewardRec> {
        let run = || -> Sql<Vec<RewardRec>> {
            self.db
                .prepare_cached(
                    "SELECT slot, points, amount, fees FROM rewards
                     WHERE who = ?1 AND slot < ?2 ORDER BY slot DESC LIMIT ?3",
                )?
                .query_map(params![&who.0[..], int(before), limit as i64], |r| {
                    Ok(RewardRec {
                        slot: r.get::<_, i64>(0)? as u64,
                        points: r.get::<_, i64>(1)? as u64,
                        amount: r.get::<_, i64>(2)? as u128,
                        fees: r.get::<_, i64>(3)? as u128,
                    })
                })?
                .collect()
        };
        run().unwrap_or_default()
    }

    /// Epochs below `before`, newest first, with what their slots added up to.
    /// Counted from 0 here (`slot / slots_per_epoch`); the chain counts
    /// from 1 (`epoch_of`), and the API reports the chain's numbers.
    pub fn epochs(&self, slots_per_epoch: u64, before: u64, limit: usize) -> Vec<EpochRec> {
        let per = int(slots_per_epoch.max(1));
        let run = || -> Sql<Vec<EpochRec>> {
            let mut epochs: Vec<EpochRec> = self
                .db
                .prepare_cached(
                    "SELECT slot / ?1 AS e, count(*), sum(tx_count), sum(fees), sum(minted),
                            min(time_ms), max(time_ms)
                     FROM blocks WHERE slot / ?1 < ?2 GROUP BY e ORDER BY e DESC LIMIT ?3",
                )?
                .query_map(params![per, int(before), limit as i64], |r| {
                    Ok(EpochRec {
                        epoch: r.get::<_, i64>(0)? as u64,
                        blocks: r.get::<_, i64>(1)? as u64,
                        skipped: 0,
                        txs: r.get::<_, i64>(2)? as u64,
                        fees: r.get::<_, i64>(3)? as u128,
                        minted: r.get::<_, i64>(4)? as u128,
                        first_ms: r.get::<_, i64>(5)? as u64,
                        last_ms: r.get::<_, i64>(6)? as u64,
                    })
                })?
                .collect::<Sql<_>>()?;
            let mut skipped = self.db.prepare_cached(
                "SELECT count(*) FROM skips WHERE slot >= ?1 * ?2 AND slot < (?1 + 1) * ?2",
            )?;
            for epoch in &mut epochs {
                epoch.skipped = skipped
                    .query_row(params![int(epoch.epoch), per], |r| r.get::<_, i64>(0))?
                    as u64;
            }
            Ok(epochs)
        };
        run().unwrap_or_default()
    }

    // ── Over time ───────────────────────────────────────────────────────
    /// Totals per `bucket_ms` of block time (skipped slots by when this node
    /// played them), from `since_ms` on, keyed by bucket number
    /// (`time_ms / bucket_ms`).
    pub fn buckets(
        &self,
        bucket_ms: u64,
        since_ms: u64,
    ) -> std::collections::BTreeMap<u64, BucketRec> {
        let mut out: std::collections::BTreeMap<u64, BucketRec> = std::collections::BTreeMap::new();
        let (b, since) = (int(bucket_ms.max(1)), int(since_ms));
        let run = |out: &mut std::collections::BTreeMap<u64, BucketRec>| -> Sql<()> {
            let mut blocks = self.db.prepare_cached(
                "SELECT time_ms / ?1, count(*), sum(tx_count), sum(fees), sum(minted), sum(gas)
                 FROM blocks WHERE time_ms >= ?2 GROUP BY 1",
            )?;
            let rows = blocks.query_map(params![b, since], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)? as u128,
                    r.get::<_, i64>(4)? as u128,
                    r.get::<_, i64>(5)? as u64,
                ))
            })?;
            for row in rows {
                let (k, blocks, txs, fees, minted, gas) = row?;
                let e = out.entry(k).or_default();
                (e.blocks, e.txs, e.fees, e.minted, e.gas) = (blocks, txs, fees, minted, gas);
            }
            // The rest are plain counts per bucket.
            for (sql, set) in [
                (
                    "SELECT seen_ms / ?1, count(*) FROM skips WHERE seen_ms >= ?2 GROUP BY 1",
                    (|e: &mut BucketRec, n| e.skipped = n) as fn(&mut BucketRec, u64),
                ),
                (
                    "SELECT t.time_ms / ?1, count(DISTINCT a.address) FROM address_txs a
                     JOIN txs t ON t.seq = a.seq WHERE t.time_ms >= ?2 GROUP BY 1",
                    |e, n| e.active = n,
                ),
                (
                    "SELECT t.time_ms / ?1, count(*) FROM
                       (SELECT min(seq) AS first FROM address_txs GROUP BY address) f
                     JOIN txs t ON t.seq = f.first WHERE t.time_ms >= ?2 GROUP BY 1",
                    |e, n| e.new_accounts = n,
                ),
                (
                    "SELECT t.time_ms / ?1, count(*) FROM token_transfers x
                     JOIN txs t ON t.seq = x.seq WHERE t.time_ms >= ?2 GROUP BY 1",
                    |e, n| e.token_transfers = n,
                ),
                (
                    "SELECT t.time_ms / ?1, count(*) FROM tokens k
                     JOIN txs t ON t.seq = k.first_seq WHERE t.time_ms >= ?2 GROUP BY 1",
                    |e, n| e.new_tokens = n,
                ),
            ] {
                let mut statement = self.db.prepare_cached(sql)?;
                let rows = statement.query_map(params![b, since], |r| {
                    Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))
                })?;
                for row in rows {
                    let (k, n) = row?;
                    set(out.entry(k).or_default(), n);
                }
            }
            Ok(())
        };
        if let Err(e) = run(&mut out) {
            eprintln!("qwill: the explorer index could not add up its history: {e}");
        }
        out
    }

    /// The first block's time, if there is a block.
    pub fn first_block_ms(&self) -> Option<u64> {
        self.db
            .prepare_cached("SELECT min(time_ms) FROM blocks")
            .and_then(|mut s| s.query_row([], |r| r.get::<_, Option<i64>>(0)))
            .ok()
            .flatten()
            .map(|t| t as u64)
    }

    /// New coins minted in blocks at or after `since_ms` (for the supply line).
    pub fn minted_since(&self, since_ms: u64) -> u128 {
        self.db
            .prepare_cached("SELECT coalesce(sum(minted), 0) FROM blocks WHERE time_ms >= ?1")
            .and_then(|mut s| s.query_row(params![int(since_ms)], |r| r.get::<_, i64>(0)))
            .map_or(0, |n| n as u128)
    }

    // ── Tokens ──────────────────────────────────────────────────────────
    pub fn token(&self, address: Address) -> Option<TokenRec> {
        self.many_tokens("WHERE address = ?1", params![&address.0[..]])
            .pop()
    }

    /// Tokens with this symbol (any case), most holders first.
    pub fn tokens_by_symbol(&self, symbol: &str) -> Vec<TokenRec> {
        self.many_tokens(
            "WHERE symbol = ?1 COLLATE NOCASE ORDER BY holders DESC LIMIT 20",
            params![symbol],
        )
    }

    /// Tokens, most holders first, skipping `offset`.
    pub fn tokens(&self, offset: usize, limit: usize) -> Vec<TokenRec> {
        self.many_tokens(
            "ORDER BY holders DESC, transfers DESC, first_seq ASC LIMIT ?1 OFFSET ?2",
            params![limit as i64, offset as i64],
        )
    }

    pub fn token_count(&self) -> u64 {
        self.count("SELECT count(*) FROM tokens", [])
    }

    /// A token's biggest holders, skipping `offset`.
    pub fn token_holders(
        &self,
        token: Address,
        offset: usize,
        limit: usize,
    ) -> Vec<(Address, u128)> {
        let run = || -> Sql<Vec<(Address, u128)>> {
            self.db
                .prepare_cached(
                    "SELECT holder, balance FROM token_balances WHERE token = ?1
                     ORDER BY balance DESC LIMIT ?2 OFFSET ?3",
                )?
                .query_map(params![&token.0[..], limit as i64, offset as i64], |r| {
                    let holder: Vec<u8> = r.get(0)?;
                    let balance: Vec<u8> = r.get(1)?;
                    Ok((
                        Address::from_slice(&holder).unwrap_or(Address::ZERO),
                        amount_of(&balance),
                    ))
                })?
                .collect()
        };
        run().unwrap_or_default()
    }

    /// The tokens `holder` has a balance of, most widely held tokens first.
    pub fn holdings(&self, holder: Address) -> Vec<(TokenRec, u128)> {
        let run = || -> Sql<Vec<(Address, u128)>> {
            self.db
                .prepare_cached(
                    "SELECT token, balance FROM token_balances WHERE holder = ?1 LIMIT 500",
                )?
                .query_map(params![&holder.0[..]], |r| {
                    let token: Vec<u8> = r.get(0)?;
                    let balance: Vec<u8> = r.get(1)?;
                    Ok((
                        Address::from_slice(&token).unwrap_or(Address::ZERO),
                        amount_of(&balance),
                    ))
                })?
                .collect()
        };
        let mut out: Vec<(TokenRec, u128)> = run()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(token, balance)| Some((self.token(token)?, balance)))
            .collect();
        out.sort_by_key(|(token, _)| std::cmp::Reverse(token.holders));
        out
    }

    /// Token transfers numbered below `before`, newest first: of `token`
    /// when given, to or from `address` when given.
    pub fn token_transfers(
        &self,
        token: Option<Address>,
        address: Option<Address>,
        before: u64,
        limit: usize,
    ) -> Vec<TransferRec> {
        let mut sql = String::from(
            "SELECT x.seq, x.idx, x.token, x.sender, x.receiver, x.amount, t.slot, t.time_ms, t.id
             FROM token_transfers x JOIN txs t ON t.seq = x.seq WHERE x.seq < ?1",
        );
        if token.is_some() {
            sql.push_str(" AND x.token = ?3");
        }
        if address.is_some() {
            sql.push_str(" AND (x.sender = ?4 OR x.receiver = ?4)");
        }
        sql.push_str(" ORDER BY x.seq DESC, x.idx DESC LIMIT ?2");
        let before = int(before);
        let limit = limit as i64;
        let token = token.map(|t| t.0.to_vec());
        let address = address.map(|a| a.0.to_vec());
        let null = rusqlite::types::Null;
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&before, &limit];
        match (&token, &address) {
            (Some(t), Some(a)) => {
                args.push(t);
                args.push(a);
            }
            (Some(t), None) => args.push(t),
            (None, Some(a)) => {
                args.push(&null);
                args.push(a);
            }
            (None, None) => {}
        }
        let run = || -> Sql<Vec<TransferRec>> {
            let mut statement = self.db.prepare_cached(&sql)?;
            let rows = statement.query_map(args.as_slice(), |r| {
                let address = |i: usize| -> Sql<Address> {
                    let bytes: Vec<u8> = r.get(i)?;
                    Ok(Address::from_slice(&bytes).unwrap_or(Address::ZERO))
                };
                let amount: Vec<u8> = r.get(5)?;
                let tx: Vec<u8> = r.get(8)?;
                Ok(TransferRec {
                    seq: r.get::<_, i64>(0)? as u64,
                    index: r.get::<_, i64>(1)? as usize,
                    token: address(2)?,
                    from: address(3)?,
                    to: address(4)?,
                    amount: amount_of(&amount),
                    slot: r.get::<_, i64>(6)? as u64,
                    time_ms: r.get::<_, i64>(7)? as u64,
                    tx: tx.try_into().unwrap_or([0; 32]),
                })
            })?;
            rows.collect()
        };
        run().unwrap_or_default()
    }

    /// Nested calls to or from `address`, numbered below `before`, newest
    /// first: the transaction they ran in, and which of its frames.
    pub fn internal_calls(
        &self,
        address: Address,
        before: u64,
        limit: usize,
    ) -> Vec<(TxRec, usize)> {
        let run = || -> Sql<Vec<(u64, usize)>> {
            self.db
                .prepare_cached(
                    "SELECT seq, idx FROM calls WHERE (sender = ?1 OR receiver = ?1) AND seq < ?2
                     ORDER BY seq DESC, idx ASC LIMIT ?3",
                )?
                .query_map(params![&address.0[..], int(before), limit as i64], |r| {
                    Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as usize))
                })?
                .collect()
        };
        let mut out: Vec<(TxRec, usize)> = Vec::new();
        for (seq, frame) in run().unwrap_or_default() {
            if let Some(tx) = self.tx(seq) {
                out.push((tx, frame));
            }
        }
        out
    }

    /// How many nested calls are to or from `address`.
    pub fn internal_count_of(&self, address: Address) -> u64 {
        self.count(
            "SELECT count(*) FROM calls WHERE sender = ?1 OR receiver = ?1",
            params![&address.0[..]],
        )
    }

    /// How many token transfers are to or from `address`.
    pub fn token_transfer_count_of(&self, address: Address) -> u64 {
        self.count(
            "SELECT count(*) FROM token_transfers WHERE sender = ?1 OR receiver = ?1",
            params![&address.0[..]],
        )
    }

    fn many_tokens(&self, filter: &str, args: impl rusqlite::Params) -> Vec<TokenRec> {
        let run = || -> Sql<Vec<TokenRec>> {
            self.db
                .prepare_cached(&format!(
                    "SELECT address, name, symbol, decimals, supply, holders, transfers, first_seq,
                            creator FROM tokens {filter}"
                ))?
                .query_map(args, |r| {
                    let address: Vec<u8> = r.get(0)?;
                    let supply: Vec<u8> = r.get(4)?;
                    let creator: Option<Vec<u8>> = r.get(8)?;
                    Ok(TokenRec {
                        address: Address::from_slice(&address).unwrap_or(Address::ZERO),
                        name: r.get(1)?,
                        symbol: r.get(2)?,
                        decimals: r
                            .get::<_, Option<i64>>(3)?
                            .and_then(|d| u8::try_from(d).ok()),
                        supply: amount_of(&supply),
                        holders: r.get::<_, i64>(5)? as u64,
                        transfers: r.get::<_, i64>(6)? as u64,
                        first_seq: r.get::<_, i64>(7)? as u64,
                        creator: creator.and_then(|c| Address::from_slice(&c)),
                    })
                })?
                .collect()
        };
        run().unwrap_or_default()
    }

    fn count(&self, sql: &str, args: impl rusqlite::Params) -> u64 {
        self.db
            .prepare_cached(sql)
            .and_then(|mut s| s.query_row(args, |r| r.get::<_, i64>(0)))
            .map_or(0, |n| n as u64)
    }

    fn one_block(&self, filter: &str, args: impl rusqlite::Params) -> Option<BlockRec> {
        self.db
            .prepare_cached(&format!("{BLOCK_COLUMNS} {filter}"))
            .and_then(|mut s| s.query_row(args, block_row).optional())
            .ok()
            .flatten()
    }

    fn many_blocks(&self, filter: &str, args: impl rusqlite::Params) -> Vec<BlockRec> {
        let run = || -> Sql<Vec<BlockRec>> {
            let mut statement = self
                .db
                .prepare_cached(&format!("{BLOCK_COLUMNS} {filter}"))?;
            let rows = statement.query_map(args, block_row)?;
            rows.collect()
        };
        run().unwrap_or_default()
    }

    fn many_txs(&self, sql: &str, args: impl rusqlite::Params) -> Vec<TxRec> {
        let run = || -> Sql<Vec<TxRec>> {
            let mut statement = self.db.prepare_cached(sql)?;
            let rows = statement.query_map(args, |r| {
                let report: Vec<u8> = r.get(5)?;
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as usize,
                    r.get::<_, i64>(3)? as u64,
                    r.get::<_, i64>(4)? as u64,
                    report,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (seq, slot, index, time_ms, seen_ms, report) = row?;
                // A row this file wrote always decodes; skip one that does not.
                if let Some(report) = decode_report(&report) {
                    out.push(TxRec {
                        seq,
                        slot,
                        index,
                        time_ms,
                        seen_ms,
                        report,
                    });
                }
            }
            Ok(out)
        };
        run().unwrap_or_default()
    }
}

const BLOCK_COLUMNS: &str = "SELECT slot, hash, parent, proposer, time_ms, seen_ms, validators,
    quorum, bad_votes, first_seq, tx_count, gas, fees, minted, extra, state_root, base_fee
    FROM blocks";

fn block_row(r: &rusqlite::Row) -> Sql<BlockRec> {
    let hash: Vec<u8> = r.get(1)?;
    let parent: Vec<u8> = r.get(2)?;
    let proposer: Vec<u8> = r.get(3)?;
    let extra: Vec<u8> = r.get(14)?;
    let state_root: Vec<u8> = r.get(15)?;
    let (voters, absent, rewards, released) = decode_extra(&extra).unwrap_or_default();
    Ok(BlockRec {
        slot: r.get::<_, i64>(0)? as u64,
        hash: hash.try_into().unwrap_or([0; 32]),
        parent: parent.try_into().unwrap_or([0; 32]),
        proposer: Address::from_slice(&proposer).unwrap_or(Address::ZERO),
        time_ms: r.get::<_, i64>(4)? as u64,
        seen_ms: r.get::<_, i64>(5)? as u64,
        validators: r.get::<_, i64>(6)? as usize,
        quorum: r.get::<_, i64>(7)? as usize,
        bad_votes: r.get::<_, i64>(8)? as usize,
        first_seq: r.get::<_, i64>(9)? as u64,
        tx_count: r.get::<_, i64>(10)? as usize,
        gas: r.get::<_, i64>(11)? as u64,
        fees: r.get::<_, i64>(12)? as u128,
        base_fee: r.get::<_, i64>(16)? as u128,
        voters,
        absent,
        rewards,
        released,
        state_root: state_root.try_into().unwrap_or([0; 32]),
    })
}

/// SQLite integers are signed; ours never come near 2^63.
fn int(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A QWL amount as an SQLite integer (the whole supply fits many times over).
fn coins(n: u128) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A 16-byte big-endian token amount.
fn amount_of(bytes: &[u8]) -> u128 {
    bytes.try_into().map(u128::from_be_bytes).unwrap_or(0)
}

fn events_of(outcome: &TxOutcome) -> Option<(&Vec<Event>, &Vec<Address>)> {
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

// ── The encoding ────────────────────────────────────────────────────────
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u128(&mut self, v: u128) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn raw(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.u64(v.len() as u64).raw(v)
    }
    fn address(&mut self, a: &Address) -> &mut Self {
        self.raw(&a.0)
    }
    fn addresses(&mut self, list: &[Address]) -> &mut Self {
        self.u64(list.len() as u64);
        for a in list {
            self.address(a);
        }
        self
    }
    fn opt(&mut self, v: Option<u64>) -> &mut Self {
        match v {
            Some(v) => self.u8(1).u64(v),
            None => self.u8(0),
        }
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap_or_default()))
    }
    fn u128(&mut self) -> Option<u128> {
        self.take(16)
            .map(|b| u128::from_le_bytes(b.try_into().unwrap_or_default()))
    }
    fn len(&mut self) -> Option<usize> {
        let n = usize::try_from(self.u64()?).ok()?;
        // Never more items than bytes left: a damaged length cannot make a
        // huge allocation.
        (n <= self.0.len()).then_some(n)
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.len()?;
        self.take(n).map(<[u8]>::to_vec)
    }
    fn hash(&mut self) -> Option<Hash> {
        self.take(32)?.try_into().ok()
    }
    fn address(&mut self) -> Option<Address> {
        Address::from_slice(self.take(ADDRESS_LEN)?)
    }
    fn addresses(&mut self) -> Option<Vec<Address>> {
        let n = self.len()?;
        (0..n).map(|_| self.address()).collect()
    }
    fn opt(&mut self) -> Option<Option<u64>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.u64()?)),
            _ => None,
        }
    }
    fn text(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?).ok()
    }
    fn done(&self) -> bool {
        self.0.is_empty()
    }
}

fn encode_extra(done: &Finalized) -> Vec<u8> {
    let mut out = Out::default();
    out.addresses(&done.voters).addresses(&done.absent);
    out.u64(done.rewards.len() as u64);
    for r in &done.rewards {
        out.address(&r.who)
            .u64(r.points)
            .u128(r.amount)
            .u128(r.fees);
    }
    out.u64(done.released.len() as u64);
    for r in &done.released {
        out.address(&r.who).u128(r.amount);
    }
    out.0
}

type Extra = (
    Vec<Address>,
    Vec<Address>,
    Vec<Reward>,
    Vec<(Address, u128)>,
);

fn decode_extra(bytes: &[u8]) -> Option<Extra> {
    let mut input = In(bytes);
    let voters = input.addresses()?;
    let absent = input.addresses()?;
    let n = input.len()?;
    let rewards = (0..n)
        .map(|_| {
            Some(Reward {
                who: input.address()?,
                points: input.u64()?,
                amount: input.u128()?,
                fees: input.u128()?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let n = input.len()?;
    let released = (0..n)
        .map(|_| Some((input.address()?, input.u128()?)))
        .collect::<Option<Vec<_>>>()?;
    input.done().then_some((voters, absent, rewards, released))
}

fn encode_events(out: &mut Out, events: &[Event], emitters: &[Address]) {
    out.u64(events.len() as u64);
    for event in events {
        out.bytes(&event.encode());
    }
    out.addresses(emitters);
}

fn decode_events(input: &mut In) -> Option<(Vec<Event>, Vec<Address>)> {
    let n = input.len()?;
    let events = (0..n)
        .map(|_| Event::decode(&input.bytes()?).ok())
        .collect::<Option<Vec<_>>>()?;
    Some((events, input.addresses()?))
}

pub(super) fn encode_report(tx: &TxReport) -> Vec<u8> {
    let mut out = Out::default();
    out.raw(&tx.id);
    match tx.sender {
        Some(sender) => out.u8(1).address(&sender),
        None => out.u8(0),
    };
    out.u128(tx.fee).u128(tx.burned).u128(tx.tip);
    match &tx.kind {
        TxKind::Transfer { coin, to, amount } => {
            out.u8(0).u8(coin.id()).address(to).u128(*amount);
        }
        TxKind::Call {
            contract,
            value,
            input,
        } => {
            out.u8(1).address(contract).u64(value.len() as u64);
            for (coin, amount) in value {
                out.u8(coin.id()).u128(*amount);
            }
            out.bytes(input);
        }
        TxKind::Announce => {
            out.u8(2);
        }
        TxKind::Leave => {
            out.u8(3);
        }
        TxKind::Deploy { bytes } => {
            out.u8(4).u64(*bytes as u64);
        }
        TxKind::ProposeRuntime { bytes, hash } => {
            out.u8(5).u64(*bytes as u64).raw(hash);
        }
        TxKind::ApproveRuntime { hash } => {
            out.u8(6).raw(hash);
        }
        TxKind::Evidence { offender, slot } => {
            out.u8(7).address(offender).u64(*slot);
        }
    }
    match &tx.outcome {
        TxOutcome::Ok {
            gas_used,
            events,
            emitters,
        } => {
            out.u8(0).u64(*gas_used);
            encode_events(&mut out, events, emitters);
        }
        TxOutcome::Deployed {
            contract,
            gas_used,
            events,
            emitters,
        } => {
            out.u8(1).address(contract).u64(*gas_used);
            encode_events(&mut out, events, emitters);
        }
        TxOutcome::Moved => {
            out.u8(2);
        }
        TxOutcome::Announced { first_slot, joined } => {
            out.u8(3).u64(*first_slot).u8(u8::from(*joined));
        }
        TxOutcome::Leaving { leaves_at } => {
            out.u8(4).u64(*leaves_at);
        }
        TxOutcome::Proposed {
            hash,
            version,
            approvals,
            needed,
            activates_at,
        } => {
            out.u8(5)
                .raw(hash)
                .u64(u64::from(*version))
                .u64(*approvals as u64)
                .u64(*needed as u64)
                .opt(*activates_at);
        }
        TxOutcome::Approved {
            hash,
            approvals,
            needed,
            activates_at,
        } => {
            out.u8(6)
                .raw(hash)
                .u64(*approvals as u64)
                .u64(*needed as u64)
                .opt(*activates_at);
        }
        TxOutcome::Failed { reason, gas_used } => {
            out.u8(7).bytes(reason.as_bytes()).u64(*gas_used);
        }
        TxOutcome::Rejected { reason } => {
            out.u8(8).bytes(reason.as_bytes());
        }
        TxOutcome::Slashed {
            offender,
            taken,
            paid,
            burned,
            leaves_at,
            correlated,
        } => {
            out.u8(9)
                .address(offender)
                .u128(*taken)
                .u128(*paid)
                .u128(*burned)
                .u64(*leaves_at)
                .u64(correlated.len() as u64);
            for (who, amount) in correlated {
                out.address(who).u128(*amount);
            }
        }
    }
    out.u64(tx.calls.len() as u64);
    for frame in &tx.calls {
        out.u8(frame.depth)
            .u8(match frame.kind {
                FrameKind::Call => 0,
                FrameKind::View => 1,
                FrameKind::Create => 2,
            })
            .address(&frame.from)
            .address(&frame.to)
            .u64(frame.value.len() as u64);
        for (asset, amount) in &frame.value {
            out.u64(asset.0).u128(*amount);
        }
        out.opt(frame.method.map(u64::from))
            .u64(u64::from(frame.input_len))
            .u64(frame.gas_used)
            .opt(frame.error.map(u64::from));
    }
    out.0
}

pub(super) fn decode_report(bytes: &[u8]) -> Option<TxReport> {
    let mut input = In(bytes);
    let id = input.hash()?;
    let sender = match input.u8()? {
        0 => None,
        1 => Some(input.address()?),
        _ => return None,
    };
    let fee = input.u128()?;
    let (burned, tip) = (input.u128()?, input.u128()?);
    let kind = match input.u8()? {
        0 => TxKind::Transfer {
            coin: Coin::from_id(input.u8()?)?,
            to: input.address()?,
            amount: input.u128()?,
        },
        1 => {
            let contract = input.address()?;
            let n = input.len()?;
            let value = (0..n)
                .map(|_| Some((Coin::from_id(input.u8()?)?, input.u128()?)))
                .collect::<Option<Vec<_>>>()?;
            TxKind::Call {
                contract,
                value,
                input: input.bytes()?,
            }
        }
        2 => TxKind::Announce,
        3 => TxKind::Leave,
        4 => TxKind::Deploy {
            bytes: usize::try_from(input.u64()?).ok()?,
        },
        5 => TxKind::ProposeRuntime {
            bytes: usize::try_from(input.u64()?).ok()?,
            hash: input.hash()?,
        },
        6 => TxKind::ApproveRuntime {
            hash: input.hash()?,
        },
        7 => TxKind::Evidence {
            offender: input.address()?,
            slot: input.u64()?,
        },
        _ => return None,
    };
    let outcome = match input.u8()? {
        0 => {
            let gas_used = input.u64()?;
            let (events, emitters) = decode_events(&mut input)?;
            TxOutcome::Ok {
                gas_used,
                events,
                emitters,
            }
        }
        1 => {
            let contract = input.address()?;
            let gas_used = input.u64()?;
            let (events, emitters) = decode_events(&mut input)?;
            TxOutcome::Deployed {
                contract,
                gas_used,
                events,
                emitters,
            }
        }
        2 => TxOutcome::Moved,
        3 => TxOutcome::Announced {
            first_slot: input.u64()?,
            joined: input.u8()? != 0,
        },
        4 => TxOutcome::Leaving {
            leaves_at: input.u64()?,
        },
        5 => TxOutcome::Proposed {
            hash: input.hash()?,
            version: u32::try_from(input.u64()?).ok()?,
            approvals: usize::try_from(input.u64()?).ok()?,
            needed: usize::try_from(input.u64()?).ok()?,
            activates_at: input.opt()?,
        },
        6 => TxOutcome::Approved {
            hash: input.hash()?,
            approvals: usize::try_from(input.u64()?).ok()?,
            needed: usize::try_from(input.u64()?).ok()?,
            activates_at: input.opt()?,
        },
        7 => TxOutcome::Failed {
            reason: input.text()?,
            gas_used: input.u64()?,
        },
        8 => TxOutcome::Rejected {
            reason: input.text()?,
        },
        9 => {
            let offender = input.address()?;
            let (taken, paid, burned) = (input.u128()?, input.u128()?, input.u128()?);
            let leaves_at = input.u64()?;
            let n = input.len()?;
            let correlated = (0..n)
                .map(|_| Some((input.address()?, input.u128()?)))
                .collect::<Option<Vec<_>>>()?;
            TxOutcome::Slashed {
                offender,
                taken,
                paid,
                burned,
                leaves_at,
                correlated,
            }
        }
        _ => return None,
    };
    let n = input.len()?;
    let calls = (0..n)
        .map(|_| {
            let depth = input.u8()?;
            let kind = match input.u8()? {
                0 => FrameKind::Call,
                1 => FrameKind::View,
                2 => FrameKind::Create,
                _ => return None,
            };
            let (from, to) = (input.address()?, input.address()?);
            let n = input.len()?;
            let value = (0..n)
                .map(|_| Some((Asset(input.u64()?), input.u128()?)))
                .collect::<Option<Vec<_>>>()?;
            let method = match input.opt()? {
                Some(m) => Some(u8::try_from(m).ok()?),
                None => None,
            };
            let input_len = u32::try_from(input.u64()?).ok()?;
            let gas_used = input.u64()?;
            let error = match input.opt()? {
                Some(e) => Some(u8::try_from(e).ok()?),
                None => None,
            };
            Some(Frame {
                depth,
                kind,
                from,
                to,
                value,
                method,
                input_len,
                gas_used,
                error,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    input.done().then_some(TxReport {
        id,
        sender,
        kind,
        outcome,
        fee,
        burned,
        tip,
        calls,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(n: u8) -> Address {
        Address([n; ADDRESS_LEN])
    }

    fn reports() -> Vec<TxReport> {
        let base = |kind, outcome| TxReport {
            id: [7; 32],
            sender: Some(a(1)),
            kind,
            outcome,
            fee: 12_345,
            burned: 345,
            tip: 7,
            calls: vec![
                Frame {
                    depth: 0,
                    kind: FrameKind::Call,
                    from: a(1),
                    to: a(3),
                    value: vec![(Asset(0), 5)],
                    method: Some(1),
                    input_len: 37,
                    gas_used: 900,
                    error: None,
                },
                Frame {
                    depth: 1,
                    kind: FrameKind::Create,
                    from: a(3),
                    to: a(9),
                    value: vec![],
                    method: None,
                    input_len: 0,
                    gas_used: 12,
                    error: Some(4),
                },
            ],
        };
        vec![
            base(
                TxKind::Transfer {
                    coin: Coin::Native,
                    to: a(2),
                    amount: u128::MAX,
                },
                TxOutcome::Moved,
            ),
            base(
                TxKind::Call {
                    contract: a(3),
                    value: vec![(Coin::Native, 5)],
                    input: vec![1, 2, 3],
                },
                TxOutcome::Ok {
                    gas_used: 99,
                    events: vec![
                        Event::Log {
                            topics: vec![[9; 32], [8; 32]],
                            data: b"hello".to_vec(),
                        },
                        Event::Paused { account: a(4) },
                    ],
                    emitters: vec![a(3), a(5)],
                },
            ),
            base(
                TxKind::Deploy { bytes: 4096 },
                TxOutcome::Deployed {
                    contract: a(6),
                    gas_used: 1,
                    events: vec![],
                    emitters: vec![],
                },
            ),
            base(
                TxKind::Announce,
                TxOutcome::Announced {
                    first_slot: 2664,
                    joined: true,
                },
            ),
            base(TxKind::Leave, TxOutcome::Leaving { leaves_at: 5328 }),
            base(
                TxKind::ProposeRuntime {
                    bytes: 18_840,
                    hash: [4; 32],
                },
                TxOutcome::Proposed {
                    hash: [4; 32],
                    version: 3,
                    approvals: 1,
                    needed: 3,
                    activates_at: None,
                },
            ),
            base(
                TxKind::ApproveRuntime { hash: [4; 32] },
                TxOutcome::Approved {
                    hash: [4; 32],
                    approvals: 3,
                    needed: 3,
                    activates_at: Some(100),
                },
            ),
            base(
                TxKind::Transfer {
                    coin: Coin::Native,
                    to: a(2),
                    amount: 1,
                },
                TxOutcome::Failed {
                    reason: "out of gas — ünïcode".into(),
                    gas_used: 7,
                },
            ),
            TxReport {
                id: [1; 32],
                sender: None,
                kind: TxKind::Leave,
                outcome: TxOutcome::Rejected {
                    reason: "bad signature".into(),
                },
                fee: 0,
                burned: 0,
                tip: 0,
                calls: vec![],
            },
        ]
    }

    #[test]
    fn every_report_reads_back_the_same() {
        for report in reports() {
            let bytes = encode_report(&report);
            let back = decode_report(&bytes).expect("decodes");
            // TxReport has no PartialEq; its encoding stands in for it.
            assert_eq!(encode_report(&back), bytes, "{report:?}");
            assert_eq!(format!("{back:?}"), format!("{report:?}"));
        }
    }

    #[test]
    fn damaged_reports_are_refused_not_misread() {
        for report in reports() {
            let bytes = encode_report(&report);
            for cut in 0..bytes.len() {
                assert!(decode_report(&bytes[..cut]).is_none(), "cut at {cut}");
            }
            let mut longer = bytes.clone();
            longer.push(0);
            assert!(decode_report(&longer).is_none());
        }
        // A huge length must not allocate.
        let mut lying = vec![0u8; 32 + 1 + 16 + 1];
        lying[49] = 1; // a call
        lying.extend_from_slice(&[0; ADDRESS_LEN]);
        lying.extend_from_slice(&u64::MAX.to_le_bytes());
        assert!(decode_report(&lying).is_none());
    }
}
