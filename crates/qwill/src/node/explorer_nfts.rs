//! The explorer's NFT pages: collections, tokens, owners and transfers (a
//! child of `explorer.rs`, sharing its helpers).
//!
//! | Route                                              | What                          |
//! |----------------------------------------------------|-------------------------------|
//! | `GET /api/explorer/nfts?page=N`                    | collections, busiest first    |
//! | `GET /api/explorer/collection?address=0x…&page=N`  | one collection and its tokens |
//! | `GET /api/explorer/nft?address=0x…&id=N`           | one token: URI, owners, moves |
//! | `GET /api/explorer/nft_transfers?…&before=SEQ`     | transfers, by collection, token or account |
//!
//! Dev notes:
//! - URIs and live supply are read from the contract (a dry run, method 15
//!   for both `Nft` and `Editions`), so a contract that answers differently
//!   still shows what it says. A URI is shown as text and linked only when
//!   it is `https:`, `ipfs:` or `ar:`; pages decide whether to show images.

use super::{bad, hex, limit, need, page, Address, Obj, Request};
use crate::node::actions::Reply;
use crate::node::index::{CollectionRec, ItemRec, NftTransferRec, KIND_NFT};
use crate::node::json::array;
use crate::node::state::Node;
use qwill_chain::Chain;
use qwill_contracts::Reader;

/// What a collection says it is: its `name` and `symbol` views (methods 12
/// and 13 in `Nft` and `Editions`). `None` unless both answer with text a
/// page can show (the token rules: `Metadata::check`).
pub(super) fn read_collection_names(
    chain: &Chain,
    collection: Address,
) -> Option<(String, String)> {
    let text = |method: u8| {
        let bytes = view(chain, collection, &[method])?;
        let mut reader = Reader::new(&bytes);
        let text = std::str::from_utf8(reader.bytes().ok()?).ok()?.to_string();
        reader.end().ok()?;
        Some(text)
    };
    let (name, symbol) = (text(12)?, text(13)?);
    qwill_contracts::TokenMetadata {
        name: name.as_bytes().to_vec(),
        symbol: symbol.as_bytes().to_vec(),
        decimals: 0,
    }
    .check()
    .ok()?;
    Some((name, symbol))
}

fn view(chain: &Chain, contract: Address, input: &[u8]) -> Option<Vec<u8>> {
    chain
        .contracts
        .dry_run(contract, Address::ZERO, chain.next_slot(), 200_000, input)
        .ok()?
        .result
        .ok()
}

/// Token `id`'s URI as the contract gives it (method 15), if it is text.
fn read_uri(chain: &Chain, collection: Address, id: u64) -> Option<String> {
    let input = qwill_contracts::Writer::new().byte(15).number(id).finish();
    let bytes = view(chain, collection, &input)?;
    let mut reader = Reader::new(&bytes);
    let uri = std::str::from_utf8(reader.bytes().ok()?).ok()?.to_string();
    reader.end().ok()?;
    (!uri.chars().any(char::is_control)).then_some(uri)
}

/// Whether pages may link a URI: only schemes that cannot run code.
fn linkable(uri: &str) -> bool {
    ["https://", "ipfs://", "ar://"]
        .iter()
        .any(|scheme| uri.starts_with(scheme))
}

fn kind_name(kind: u8) -> &'static str {
    if kind == KIND_NFT {
        "nft"
    } else {
        "editions"
    }
}

fn number(request: &Request, key: &str) -> Result<Option<u64>, String> {
    request
        .param(key)
        .map(|v| v.parse::<u64>().map_err(|_| bad(key)))
        .transpose()
}

impl Node {
    /// A collection in lists and labels.
    pub(super) fn collection_json(&self, c: &CollectionRec) -> String {
        let mut out = Obj::new()
            .str("address", &c.address.to_string())
            .str("kind", kind_name(c.kind))
            .num("items", c.items)
            .num("transfers", c.transfers)
            .num("holders", self.explorer.index.collection_holders(c.address))
            .num("first_seq", c.first_seq);
        if let (Some(name), Some(symbol)) = (&c.name, &c.symbol) {
            out = out.str("name", name).str("symbol", symbol);
        }
        if let Some(creator) = c.creator {
            out = out.raw("creator", &self.party(creator));
        }
        out.finish()
    }

    fn collection_label(&self, collection: Address) -> String {
        let mut out = Obj::new().str("address", &collection.to_string());
        if let Some(c) = self.explorer.index.collection(collection) {
            out = out.str("kind", kind_name(c.kind));
            if let (Some(name), Some(symbol)) = (c.name, c.symbol) {
                out = out.str("name", &name).str("symbol", &symbol);
            }
        }
        out.finish()
    }

    fn item_json(&self, item: &ItemRec, uri: bool) -> String {
        let index = &self.explorer.index;
        let mut out = Obj::new()
            .num("id", item.id)
            .big("supply", item.supply)
            .num("first_seq", item.first_seq);
        if let Some((owner, _)) = index.nft_owners(item.collection, item.id, 1).first() {
            out = out.raw("owner", &self.party(*owner));
        }
        if uri {
            if let Some(uri) = read_uri(self.net.chain(), item.collection, item.id) {
                out = out.str("uri", &uri).flag("linkable", linkable(&uri));
            }
        }
        out.finish()
    }

    fn nft_transfer_json(&self, x: &NftTransferRec) -> String {
        Obj::new()
            .num("seq", x.seq)
            .num("index", x.index as u64)
            .str("tx", &hex(&x.tx))
            .num("slot", x.slot)
            .num("time_ms", x.time_ms)
            .raw("collection", &self.collection_label(x.collection))
            .num("id", x.id)
            .raw("from", &self.party(x.from))
            .raw("to", &self.party(x.to))
            .big("amount", x.amount)
            .finish()
    }

    /// `GET /api/explorer/nfts?page=N&limit=N`.
    pub(super) fn explorer_nfts(&self, request: &Request) -> Reply {
        let want = limit(request);
        let index = &self.explorer.index;
        let mut found = index.collections(page(request)? * want, want + 1);
        let more = found.len() > want;
        found.truncate(want);
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .num("total", index.collection_count())
            .str("factory", &qwill_chain::collections_address().to_string())
            .raw(
                "collections",
                &array(found.iter().map(|c| self.collection_json(c))),
            )
            .finish())
    }

    /// `GET /api/explorer/collection?address=0x…&page=N&limit=N`.
    pub(super) fn explorer_collection(&self, request: &Request) -> Reply {
        let address = self.account_address(need(request, "address")?)?;
        let index = &self.explorer.index;
        let collection = index
            .collection(address)
            .ok_or("that address is not an NFT collection: no NFT events from it")?;
        let want = limit(request).min(48);
        let mut items = index.nft_items(address, page(request)? * want, want + 1);
        let more = items.len() > want;
        items.truncate(want);
        let transfers = index.nft_transfers(Some(address), None, None, u64::MAX, 25);
        Ok(Obj::new()
            .flag("ok", true)
            .raw("collection", &self.collection_json(&collection))
            .flag("more", more)
            .raw(
                "items",
                &array(items.iter().map(|i| self.item_json(i, true))),
            )
            .raw(
                "transfers",
                &array(transfers.iter().map(|x| self.nft_transfer_json(x))),
            )
            .finish())
    }

    /// `GET /api/explorer/nft?address=0x…&id=N`.
    pub(super) fn explorer_nft(&self, request: &Request) -> Reply {
        let address = self.account_address(need(request, "address")?)?;
        let id = number(request, "id")?.ok_or("id is missing")?;
        let index = &self.explorer.index;
        let collection = index
            .collection(address)
            .ok_or("that address is not an NFT collection")?;
        let item = index
            .nft_item(address, id)
            .ok_or_else(|| format!("no token {id} in this collection"))?;
        let owners = index.nft_owners(address, id, 50);
        let transfers = index.nft_transfers(Some(address), Some(id), None, u64::MAX, 50);
        Ok(Obj::new()
            .flag("ok", true)
            .raw("collection", &self.collection_json(&collection))
            .raw("item", &self.item_json(&item, true))
            .raw(
                "owners",
                &array(owners.iter().map(|(who, amount)| {
                    Obj::new()
                        .raw("account", &self.party(*who))
                        .big("amount", *amount)
                        .finish()
                })),
            )
            .raw(
                "transfers",
                &array(transfers.iter().map(|x| self.nft_transfer_json(x))),
            )
            .finish())
    }

    /// `GET /api/explorer/nft_transfers?collection=0x…&id=N&address=0x…&before=SEQ&limit=N`.
    pub(super) fn explorer_nft_transfers(&self, request: &Request) -> Reply {
        let collection = request
            .param("collection")
            .map(|c| self.account_address(c))
            .transpose()?;
        let address = request
            .param("address")
            .map(|a| self.account_address(a))
            .transpose()?;
        let id = number(request, "id")?;
        let before = number(request, "before")?.unwrap_or(u64::MAX);
        let want = limit(request);
        let mut found =
            self.explorer
                .index
                .nft_transfers(collection, id, address, before, want + 1);
        let more = found.len() > want;
        found.truncate(want);
        Ok(Obj::new()
            .flag("ok", true)
            .flag("more", more)
            .raw(
                "transfers",
                &array(found.iter().map(|x| self.nft_transfer_json(x))),
            )
            .finish())
    }

    /// What `holder` owns, for its address page.
    pub(super) fn nft_holdings_json(&self, holder: Address) -> String {
        array(
            self.explorer
                .index
                .nft_holdings(holder, 200)
                .into_iter()
                .map(|(collection, id, amount)| {
                    Obj::new()
                        .raw("collection", &self.collection_label(collection))
                        .num("id", id)
                        .big("amount", amount)
                        .finish()
                }),
        )
    }

    /// An NFT event in a transaction's event list.
    pub(super) fn nft_event_fields(&self, collection: Address, out: Obj) -> Obj {
        out.raw("collection", &self.collection_label(collection))
    }
}
