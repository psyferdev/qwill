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
//! - Amounts are `u128`, beyond SQLite's integers, so they are stored as
//!   16-byte big-endian blobs and added up in Rust.

use qwill_chain::{Coin, Finalized, Hash, Reward, TxKind, TxOutcome, TxReport};
use qwill_contracts::{Address, Event, ADDRESS_LEN};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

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
    validators  INTEGER NOT NULL,
    quorum      INTEGER NOT NULL,
    bad_votes   INTEGER NOT NULL,
    first_seq   INTEGER NOT NULL,
    tx_count    INTEGER NOT NULL,
    gas         INTEGER NOT NULL,
    fees        BLOB NOT NULL,
    extra       BLOB NOT NULL
);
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
CREATE INDEX logs_by_topic ON logs (topic0, seq);
";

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
    pub rewards: Vec<Reward>,
    pub released: Vec<(Address, u128)>,
}

pub struct TxRec {
    pub seq: u64,
    pub slot: u64,
    pub index: usize,
    pub time_ms: u64,
    pub seen_ms: u64,
    pub report: TxReport,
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
        .map_err(|e| format!("could not set up the explorer index: {e}"))?;
        Ok(Self {
            db,
            blocks: 0,
            oldest: None,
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
    /// `involved` names the accounts each transaction is about.
    pub fn add_block(
        &mut self,
        slot: u64,
        validators: usize,
        done: &Finalized,
        first_seq: u64,
        seen_ms: u64,
        involved: impl Fn(&TxReport) -> Vec<Address>,
    ) {
        let result = if self.batching {
            self.write_block(slot, validators, done, first_seq, seen_ms, &involved)
        } else {
            self.db
                .execute_batch("BEGIN")
                .and_then(|()| {
                    self.write_block(slot, validators, done, first_seq, seen_ms, &involved)
                })
                .and_then(|()| self.db.execute_batch("COMMIT"))
        };
        match result {
            Ok(()) => {
                self.blocks += 1;
                self.oldest.get_or_insert(slot);
            }
            Err(e) => {
                if !self.batching {
                    let _ = self.db.execute_batch("ROLLBACK");
                }
                eprintln!("qwill: the explorer index could not record slot {slot}: {e}");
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
    ) -> Sql<()> {
        self.db
            .prepare_cached(
                "INSERT INTO blocks (slot, hash, parent, proposer, time_ms, seen_ms, validators,
                 quorum, bad_votes, first_seq, tx_count, gas, fees, extra)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
                &done.fees.to_be_bytes()[..],
                encode_extra(done),
            ])?;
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
        for (index, tx) in done.txs.iter().enumerate() {
            let seq = first_seq + index as u64;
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
                    if let Event::Log { topics, .. } = event {
                        add_log.execute(params![
                            int(seq),
                            i as i64,
                            &emitter.0[..],
                            topics.first().map(|t| &t[..]),
                        ])?;
                    }
                }
            }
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
    quorum, bad_votes, first_seq, tx_count, gas, fees, extra FROM blocks";

fn block_row(r: &rusqlite::Row) -> Sql<BlockRec> {
    let hash: Vec<u8> = r.get(1)?;
    let parent: Vec<u8> = r.get(2)?;
    let proposer: Vec<u8> = r.get(3)?;
    let fees: Vec<u8> = r.get(12)?;
    let extra: Vec<u8> = r.get(13)?;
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
        fees: fees.try_into().map(u128::from_be_bytes).unwrap_or(0),
        voters,
        absent,
        rewards,
        released,
    })
}

/// SQLite integers are signed; ours never come near 2^63.
fn int(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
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
    out.u128(tx.fee);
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
        _ => return None,
    };
    input.done().then_some(TxReport {
        id,
        sender,
        kind,
        outcome,
        fee,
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
