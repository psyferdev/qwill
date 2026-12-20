//! The Collections factory: anyone makes an NFT collection in one call (one-
//! of-a-kind tokens or editions) and gets a real contract at its own
//! address, then mints and trades in it by transaction.

use qwill_chain::{
    collections_address, editions_code_hash, nft_code_hash, Body, Config, Devnet, SlotResult,
    TxKind, TxOutcome,
};
use qwill_contracts::{
    collections_method as col, editions_method as ed, nft_method as nft, Address, Event, Reader,
    Writer, KIND_EDITIONS, KIND_NFT,
};

fn steady() -> Config {
    Config {
        flaky: false,
        traffic: false,
        ..Config::default()
    }
}

fn call(contract: Address, input: Vec<u8>) -> Body {
    Body::Call {
        contract,
        gas_limit: 400_000,
        input,
    }
}

/// Plays slots until a call lands; returns its outcome.
fn landed(net: &mut Devnet) -> TxOutcome {
    for _ in 0..12 {
        if let SlotResult::Finalized(done) = net.step().result {
            if let Some(tx) = done
                .txs
                .into_iter()
                .find(|tx| matches!(tx.kind, TxKind::Call { .. }))
            {
                return tx.outcome;
            }
        }
    }
    panic!("the call never made it into a block");
}

fn ok(net: &mut Devnet) -> Vec<Event> {
    match landed(net) {
        TxOutcome::Ok { events, .. } => events,
        other => panic!("the call failed: {other:?}"),
    }
}

/// The `index`th collection the factory made.
fn made(net: &Devnet, index: u64) -> Address {
    let at = read(
        net,
        collections_address(),
        &Writer::new().byte(col::AT).number(index).finish(),
    );
    Reader::new(&at).address().unwrap()
}

fn read(net: &Devnet, contract: Address, input: &[u8]) -> Vec<u8> {
    let chain = net.chain();
    chain
        .contracts
        .dry_run(contract, Address::ZERO, chain.next_slot(), 1_000_000, input)
        .unwrap()
        .result
        .unwrap()
}

fn create(method: u8, name: &[u8], symbol: &[u8]) -> Body {
    call(
        collections_address(),
        Writer::new()
            .byte(method)
            .bytes(name)
            .bytes(symbol)
            .finish(),
    )
}

#[test]
fn a_collection_of_one_of_a_kind_tokens_made_minted_and_traded() {
    let mut net = Devnet::new(&steady()).unwrap();
    let alice = net
        .submit_as("alice", create(col::CREATE_NFT, b"Moon Cats", b"MOON"))
        .unwrap();
    ok(&mut net);
    let cats = made(&net, 0);

    // The factory lists it, with its maker and kind.
    let at = read(
        &net,
        collections_address(),
        &Writer::new().byte(col::AT).number(0).finish(),
    );
    let mut at = Reader::new(&at);
    assert_eq!(at.address().unwrap(), cats);
    assert_eq!(at.address().unwrap(), alice);
    at.number().unwrap();
    assert_eq!(at.byte().unwrap(), KIND_NFT);
    assert_eq!(net.chain().contracts.code_of(cats), Some(nft_code_hash()));

    // The maker mints to bob; bob sends it to carol.
    let bob = net.address_of("bob").unwrap();
    let carol = net.address_of("carol").unwrap();
    net.submit_as(
        "alice",
        call(
            cats,
            Writer::new()
                .byte(nft::MINT)
                .address(bob)
                .bytes(b"ipfs://bafy-cat-1")
                .finish(),
        ),
    )
    .unwrap();
    let events = ok(&mut net);
    let id = 1;
    assert!(events.contains(&Event::NftTransfer {
        from: Address::ZERO,
        to: bob,
        id
    }));
    net.submit_as(
        "bob",
        call(
            cats,
            Writer::new()
                .byte(nft::TRANSFER)
                .address(carol)
                .number(id)
                .finish(),
        ),
    )
    .unwrap();
    ok(&mut net);
    let owner = read(
        &net,
        cats,
        &Writer::new().byte(nft::OWNER_OF).number(id).finish(),
    );
    assert_eq!(Reader::new(&owner).address().unwrap(), carol);

    // Only the maker mints.
    net.submit_as(
        "bob",
        call(
            cats,
            Writer::new()
                .byte(nft::MINT)
                .address(bob)
                .bytes(b"ipfs://mine")
                .finish(),
        ),
    )
    .unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Failed { .. }));
}

#[test]
fn a_collection_of_editions_made_and_minted_in_copies() {
    let mut net = Devnet::new(&steady()).unwrap();
    net.submit_as(
        "alice",
        create(col::CREATE_EDITIONS, b"Tour Posters", b"TOUR"),
    )
    .unwrap();
    ok(&mut net);
    let posters = made(&net, 0);
    assert_eq!(
        net.chain().contracts.code_of(posters),
        Some(editions_code_hash())
    );
    let at = read(
        &net,
        collections_address(),
        &Writer::new().byte(col::AT).number(0).finish(),
    );
    let mut at = Reader::new(&at);
    let _ = (at.address(), at.address(), at.number());
    assert_eq!(at.byte().unwrap(), KIND_EDITIONS);

    net.submit_as(
        "alice",
        call(
            posters,
            Writer::new()
                .byte(ed::CREATE)
                .bytes(b"ipfs://berlin")
                .finish(),
        ),
    )
    .unwrap();
    let events = ok(&mut net);
    let id = 1;
    assert!(events.contains(&Event::UriSet { id }));
    let bob = net.address_of("bob").unwrap();
    net.submit_as(
        "alice",
        call(
            posters,
            Writer::new()
                .byte(ed::MINT)
                .address(bob)
                .number(id)
                .amount(25)
                .finish(),
        ),
    )
    .unwrap();
    ok(&mut net);
    let has = read(
        &net,
        posters,
        &Writer::new()
            .byte(ed::BALANCE_OF)
            .address(bob)
            .number(id)
            .finish(),
    );
    assert_eq!(Reader::new(&has).amount().unwrap(), 25);
    let count = read(&net, collections_address(), &[col::COUNT]);
    assert_eq!(Reader::new(&count).number().unwrap(), 1);
}

#[test]
fn a_bad_name_makes_no_collection() {
    let mut net = Devnet::new(&steady()).unwrap();
    net.submit_as("alice", create(col::CREATE_NFT, b"", b"X"))
        .unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Failed { .. }));
    let count = read(&net, collections_address(), &[col::COUNT]);
    assert_eq!(Reader::new(&count).number().unwrap(), 0);
}
