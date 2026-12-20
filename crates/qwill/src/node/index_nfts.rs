//! NFTs in the explorer index (a child of `index.rs`, so it shares its
//! private connection and helpers).
//!
//! Dev notes:
//! - **Collections are found by their events**, like tokens: a contract
//!   that emits `NftTransfer` is a one-of-a-kind collection (kind 0), one
//!   that emits `EditionTransfer` or `UriSet` is an edition collection
//!   (kind 1). Name and symbol are read from the contract when it is first
//!   seen (`Explorer::record`).
//! - **Owners are what the events add up to**: for a one-of-a-kind token,
//!   the one holder with 1; for an edition, every holder with copies. A
//!   contract's events are its own word, so amounts saturate rather than
//!   fail, as for tokens.
//! - **URIs are not copied here.** They never change in `Nft` and
//!   `Editions`, but other contracts may differ; pages read them live.

use super::{amount_of, int, Index, Sql};
use qwill_chain::Hash;
use qwill_contracts::{Address, Event};
use rusqlite::{params, OptionalExtension};

pub(super) const SCHEMA: &str = "
CREATE TABLE collections (
    address    BLOB PRIMARY KEY,
    kind       INTEGER NOT NULL,
    name       TEXT,
    symbol     TEXT,
    items      INTEGER NOT NULL,
    transfers  INTEGER NOT NULL,
    first_seq  INTEGER NOT NULL,
    creator    BLOB
) WITHOUT ROWID;
CREATE TABLE nft_items (
    collection  BLOB NOT NULL,
    id          INTEGER NOT NULL,
    supply      BLOB NOT NULL,
    first_seq   INTEGER NOT NULL,
    PRIMARY KEY (collection, id)
) WITHOUT ROWID;
CREATE TABLE nft_balances (
    collection  BLOB NOT NULL,
    id          INTEGER NOT NULL,
    holder      BLOB NOT NULL,
    amount      BLOB NOT NULL,
    PRIMARY KEY (collection, id, holder)
) WITHOUT ROWID;
CREATE INDEX nft_balances_by_holder ON nft_balances (holder, collection, id);
CREATE TABLE nft_transfers (
    seq         INTEGER NOT NULL,
    idx         INTEGER NOT NULL,
    collection  BLOB NOT NULL,
    id          INTEGER NOT NULL,
    sender      BLOB NOT NULL,
    receiver    BLOB NOT NULL,
    amount      BLOB NOT NULL,
    PRIMARY KEY (seq, idx)
) WITHOUT ROWID;
CREATE INDEX nft_transfers_by_item ON nft_transfers (collection, id, seq);
CREATE INDEX nft_transfers_by_sender ON nft_transfers (sender, seq);
CREATE INDEX nft_transfers_by_receiver ON nft_transfers (receiver, seq);
";

/// One-of-a-kind tokens (`Nft`, ERC-721).
pub const KIND_NFT: u8 = 0;
/// Editions (`Editions`, ERC-1155).
pub const KIND_EDITIONS: u8 = 1;

/// A collection, as its events describe it.
pub struct CollectionRec {
    pub address: Address,
    pub kind: u8,
    pub name: Option<String>,
    pub symbol: Option<String>,
    /// Token numbers seen (minted, or created for editions).
    pub items: u64,
    pub transfers: u64,
    pub first_seq: u64,
    pub creator: Option<Address>,
}

/// One token number in a collection.
pub struct ItemRec {
    pub collection: Address,
    pub id: u64,
    /// Copies that exist now (0 or 1 for one-of-a-kind tokens).
    pub supply: u128,
    pub first_seq: u64,
}

/// One NFT transfer (a mint from zero, a burn to zero).
pub struct NftTransferRec {
    pub seq: u64,
    pub index: usize,
    pub collection: Address,
    pub id: u64,
    pub from: Address,
    pub to: Address,
    pub amount: u128,
    pub slot: u64,
    pub time_ms: u64,
    pub tx: Hash,
}

fn address_at(r: &rusqlite::Row, i: usize) -> Sql<Address> {
    let bytes: Vec<u8> = r.get(i)?;
    Ok(Address::from_slice(&bytes).unwrap_or(Address::ZERO))
}

impl Index {
    /// Records one collection event. Returns whether the collection is new.
    pub(super) fn nft_event(
        &self,
        seq: u64,
        index: usize,
        collection: Address,
        event: &Event,
        sender: Option<Address>,
    ) -> Sql<bool> {
        let (kind, moved) = match *event {
            Event::NftTransfer { from, to, id } => (KIND_NFT, Some((id, from, to, 1))),
            Event::EditionTransfer {
                from,
                to,
                id,
                amount,
                ..
            } => (KIND_EDITIONS, Some((id, from, to, amount))),
            Event::UriSet { id } => (KIND_EDITIONS, Some((id, Address::ZERO, Address::ZERO, 0))),
            _ => return Ok(false),
        };
        let new = self
            .db
            .prepare_cached(
                "INSERT OR IGNORE INTO collections (address, kind, items, transfers, first_seq, creator)
                 VALUES (?1, ?2, 0, 0, ?3, ?4)",
            )?
            .execute(params![
                &collection.0[..],
                i64::from(kind),
                int(seq),
                sender.map(|s| s.0.to_vec())
            ])?
            == 1;
        let Some((id, from, to, amount)) = moved else {
            return Ok(new);
        };
        let added = self
            .db
            .prepare_cached(
                "INSERT OR IGNORE INTO nft_items (collection, id, supply, first_seq)
                 VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![
                &collection.0[..],
                int(id),
                &0u128.to_be_bytes()[..],
                int(seq)
            ])?;
        if added == 1 {
            self.db
                .prepare_cached("UPDATE collections SET items = items + 1 WHERE address = ?1")?
                .execute(params![&collection.0[..]])?;
        }
        if matches!(event, Event::UriSet { .. }) {
            return Ok(new);
        }
        self.db
            .prepare_cached(
                "INSERT OR REPLACE INTO nft_transfers (seq, idx, collection, id, sender, receiver, amount)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?
            .execute(params![
                int(seq),
                index as i64,
                &collection.0[..],
                int(id),
                &from.0[..],
                &to.0[..],
                &amount.to_be_bytes()[..]
            ])?;
        if !from.is_zero() {
            let had = self.nft_balance(collection, id, from)?;
            self.set_nft_balance(collection, id, from, had.saturating_sub(amount))?;
        }
        if !to.is_zero() {
            let had = self.nft_balance(collection, id, to)?;
            self.set_nft_balance(collection, id, to, had.saturating_add(amount))?;
        }
        let supply = self.nft_item(collection, id).map_or(0, |i| i.supply);
        let supply = match (from.is_zero(), to.is_zero()) {
            (true, false) => supply.saturating_add(amount),
            (false, true) => supply.saturating_sub(amount),
            _ => supply,
        };
        self.db
            .prepare_cached("UPDATE nft_items SET supply = ?3 WHERE collection = ?1 AND id = ?2")?
            .execute(params![
                &collection.0[..],
                int(id),
                &supply.to_be_bytes()[..]
            ])?;
        self.db
            .prepare_cached("UPDATE collections SET transfers = transfers + 1 WHERE address = ?1")?
            .execute(params![&collection.0[..]])?;
        Ok(new)
    }

    fn nft_balance(&self, collection: Address, id: u64, holder: Address) -> Sql<u128> {
        let found: Option<Vec<u8>> = self
            .db
            .prepare_cached(
                "SELECT amount FROM nft_balances WHERE collection = ?1 AND id = ?2 AND holder = ?3",
            )?
            .query_row(params![&collection.0[..], int(id), &holder.0[..]], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(found.map_or(0, |b| amount_of(&b)))
    }

    fn set_nft_balance(
        &self,
        collection: Address,
        id: u64,
        holder: Address,
        amount: u128,
    ) -> Sql<()> {
        if amount == 0 {
            self.db
                .prepare_cached(
                    "DELETE FROM nft_balances WHERE collection = ?1 AND id = ?2 AND holder = ?3",
                )?
                .execute(params![&collection.0[..], int(id), &holder.0[..]])?;
        } else {
            self.db
                .prepare_cached(
                    "INSERT OR REPLACE INTO nft_balances (collection, id, holder, amount)
                     VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute(params![
                    &collection.0[..],
                    int(id),
                    &holder.0[..],
                    &amount.to_be_bytes()[..]
                ])?;
        }
        Ok(())
    }

    /// Notes a collection made by a known collection contract's code, before
    /// it has minted anything (so a new, empty collection is listed).
    pub fn add_collection(
        &mut self,
        collection: Address,
        kind: u8,
        seq: u64,
        creator: Option<Address>,
    ) -> bool {
        let result = self.in_transaction(|index| {
            index
                .db
                .prepare_cached(
                    "INSERT OR IGNORE INTO collections (address, kind, items, transfers, first_seq, creator)
                     VALUES (?1, ?2, 0, 0, ?3, ?4)",
                )?
                .execute(params![
                    &collection.0[..],
                    i64::from(kind),
                    int(seq),
                    creator.map(|c| c.0.to_vec())
                ])
        });
        matches!(result, Ok(1))
    }

    /// Stores what a collection says it is (`None`: it would not say).
    pub fn set_collection_metadata(
        &mut self,
        collection: Address,
        names: Option<(String, String)>,
    ) {
        let Some((name, symbol)) = names else {
            return;
        };
        let result = self.in_transaction(|index| {
            index
                .db
                .prepare_cached("UPDATE collections SET name = ?2, symbol = ?3 WHERE address = ?1")?
                .execute(params![&collection.0[..], name, symbol])
                .map(|_| ())
        });
        if let Err(e) = result {
            eprintln!("qwill: the explorer index could not label collection {collection}: {e}");
        }
    }

    // ── Reading ─────────────────────────────────────────────────────────
    fn many_collections(&self, filter: &str, args: impl rusqlite::Params) -> Vec<CollectionRec> {
        let sql = format!(
            "SELECT address, kind, name, symbol, items, transfers, first_seq, creator
             FROM collections {filter}"
        );
        let run = || -> Sql<Vec<CollectionRec>> {
            self.db
                .prepare_cached(&sql)?
                .query_map(args, |r| {
                    let creator: Option<Vec<u8>> = r.get(7)?;
                    Ok(CollectionRec {
                        address: address_at(r, 0)?,
                        kind: r.get::<_, i64>(1)? as u8,
                        name: r.get(2)?,
                        symbol: r.get(3)?,
                        items: r.get::<_, i64>(4)? as u64,
                        transfers: r.get::<_, i64>(5)? as u64,
                        first_seq: r.get::<_, i64>(6)? as u64,
                        creator: creator.and_then(|c| Address::from_slice(&c)),
                    })
                })?
                .collect()
        };
        run().unwrap_or_default()
    }

    pub fn collection(&self, address: Address) -> Option<CollectionRec> {
        self.many_collections("WHERE address = ?1", params![&address.0[..]])
            .pop()
    }

    /// Collections, most transfers first, skipping `offset`.
    pub fn collections(&self, offset: usize, limit: usize) -> Vec<CollectionRec> {
        self.many_collections(
            "ORDER BY transfers DESC, first_seq ASC LIMIT ?1 OFFSET ?2",
            params![limit as i64, offset as i64],
        )
    }

    /// Collections whose name or symbol starts with `text` (any case).
    pub fn collections_named(&self, text: &str) -> Vec<CollectionRec> {
        let like = format!("{}%", text.replace(['%', '_'], ""));
        self.many_collections(
            "WHERE name LIKE ?1 OR symbol LIKE ?1 ORDER BY transfers DESC LIMIT 20",
            params![like],
        )
    }

    pub fn collection_count(&self) -> u64 {
        self.count("SELECT count(*) FROM collections", [])
    }

    /// How many accounts hold something in `collection`.
    pub fn collection_holders(&self, collection: Address) -> u64 {
        self.count(
            "SELECT count(DISTINCT holder) FROM nft_balances WHERE collection = ?1",
            params![&collection.0[..]],
        )
    }

    fn many_items(&self, filter: &str, args: impl rusqlite::Params) -> Vec<ItemRec> {
        let sql = format!("SELECT collection, id, supply, first_seq FROM nft_items {filter}");
        let run = || -> Sql<Vec<ItemRec>> {
            self.db
                .prepare_cached(&sql)?
                .query_map(args, |r| {
                    let supply: Vec<u8> = r.get(2)?;
                    Ok(ItemRec {
                        collection: address_at(r, 0)?,
                        id: r.get::<_, i64>(1)? as u64,
                        supply: amount_of(&supply),
                        first_seq: r.get::<_, i64>(3)? as u64,
                    })
                })?
                .collect()
        };
        run().unwrap_or_default()
    }

    pub fn nft_item(&self, collection: Address, id: u64) -> Option<ItemRec> {
        self.many_items(
            "WHERE collection = ?1 AND id = ?2",
            params![&collection.0[..], int(id)],
        )
        .pop()
    }

    /// A collection's tokens, newest number first, skipping `offset`.
    pub fn nft_items(&self, collection: Address, offset: usize, limit: usize) -> Vec<ItemRec> {
        self.many_items(
            "WHERE collection = ?1 ORDER BY id DESC LIMIT ?2 OFFSET ?3",
            params![&collection.0[..], limit as i64, offset as i64],
        )
    }

    /// Who holds token `id`, most copies first.
    pub fn nft_owners(&self, collection: Address, id: u64, limit: usize) -> Vec<(Address, u128)> {
        let run = || -> Sql<Vec<(Address, u128)>> {
            self.db
                .prepare_cached(
                    "SELECT holder, amount FROM nft_balances WHERE collection = ?1 AND id = ?2
                     ORDER BY amount DESC LIMIT ?3",
                )?
                .query_map(params![&collection.0[..], int(id), limit as i64], |r| {
                    let amount: Vec<u8> = r.get(1)?;
                    Ok((address_at(r, 0)?, amount_of(&amount)))
                })?
                .collect()
        };
        run().unwrap_or_default()
    }

    /// What `holder` owns: collection, token number and copies.
    pub fn nft_holdings(&self, holder: Address, limit: usize) -> Vec<(Address, u64, u128)> {
        let run = || -> Sql<Vec<(Address, u64, u128)>> {
            self.db
                .prepare_cached(
                    "SELECT collection, id, amount FROM nft_balances WHERE holder = ?1
                     ORDER BY collection, id DESC LIMIT ?2",
                )?
                .query_map(params![&holder.0[..], limit as i64], |r| {
                    let amount: Vec<u8> = r.get(2)?;
                    Ok((
                        address_at(r, 0)?,
                        r.get::<_, i64>(1)? as u64,
                        amount_of(&amount),
                    ))
                })?
                .collect()
        };
        run().unwrap_or_default()
    }

    /// NFT transfers numbered below `before`, newest first: of `collection`
    /// (and token `id`) when given, to or from `address` when given.
    pub fn nft_transfers(
        &self,
        collection: Option<Address>,
        id: Option<u64>,
        address: Option<Address>,
        before: u64,
        limit: usize,
    ) -> Vec<NftTransferRec> {
        let mut sql = String::from(
            "SELECT x.seq, x.idx, x.collection, x.id, x.sender, x.receiver, x.amount,
                    t.slot, t.time_ms, t.id
             FROM nft_transfers x JOIN txs t ON t.seq = x.seq WHERE x.seq < ?1",
        );
        let before = int(before);
        let limit = limit as i64;
        let collection = collection.map(|c| c.0.to_vec());
        let id = id.map(int);
        let address = address.map(|a| a.0.to_vec());
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&before, &limit];
        if let Some(c) = &collection {
            args.push(c);
            sql.push_str(&format!(" AND x.collection = ?{}", args.len()));
        }
        if let Some(i) = &id {
            args.push(i);
            sql.push_str(&format!(" AND x.id = ?{}", args.len()));
        }
        if let Some(a) = &address {
            args.push(a);
            let n = args.len();
            sql.push_str(&format!(" AND (x.sender = ?{n} OR x.receiver = ?{n})"));
        }
        sql.push_str(" ORDER BY x.seq DESC, x.idx DESC LIMIT ?2");
        let run = || -> Sql<Vec<NftTransferRec>> {
            let mut statement = self.db.prepare(&sql)?;
            let rows = statement.query_map(args.as_slice(), |r| {
                let amount: Vec<u8> = r.get(6)?;
                let tx: Vec<u8> = r.get(9)?;
                Ok(NftTransferRec {
                    seq: r.get::<_, i64>(0)? as u64,
                    index: r.get::<_, i64>(1)? as usize,
                    collection: address_at(r, 2)?,
                    id: r.get::<_, i64>(3)? as u64,
                    from: address_at(r, 4)?,
                    to: address_at(r, 5)?,
                    amount: amount_of(&amount),
                    slot: r.get::<_, i64>(7)? as u64,
                    time_ms: r.get::<_, i64>(8)? as u64,
                    tx: tx.try_into().unwrap_or([0; 32]),
                })
            })?;
            rows.collect()
        };
        run().unwrap_or_default()
    }
}
