//! Tests for the NFT contracts: `Nft` (one-of-a-kind tokens, like ERC-721)
//! and `Editions` (tokens in copies, like ERC-1155). Every call goes through
//! `dispatch`, so the call-data layouts are tested too.

use qwill_contracts::{
    editions_method as ed, nft_method as nft, Address, Editions, Error, Event, Nft, Reader, State,
    Writer, MAX_EDITIONS_BATCH, MAX_NFT_URI_LEN,
};

const GAS: u64 = 1_000_000;
const ADMIN: Address = Address::from_byte(0xA1);
const MINA: Address = Address::from_byte(0xB0);
const RUE: Address = Address::from_byte(0xC0);
const MARKET: Address = Address::from_byte(0xD0);

type Entry = fn(&mut qwill_contracts::Context<'_>, &[u8]) -> qwill_contracts::Result<Vec<u8>>;

fn deployed(entry: Entry, setup: u8) -> State {
    let mut state = State::default();
    let input = Writer::new()
        .byte(setup)
        .address(ADMIN)
        .bytes(b"Moon Cats")
        .bytes(b"MOON")
        .finish();
    state
        .call(ADMIN, 0, GAS, |ctx| entry(ctx, &input))
        .result
        .expect("deployed");
    state
}

fn run(
    state: &mut State,
    entry: Entry,
    who: Address,
    input: &[u8],
) -> qwill_contracts::Outcome<Vec<u8>> {
    state.call(who, 7, GAS, |ctx| entry(ctx, input))
}

// ── Nft ─────────────────────────────────────────────────────────────────

fn nft_state() -> State {
    deployed(Nft::dispatch, nft::DEPLOY)
}

fn n(state: &mut State, who: Address, input: &[u8]) -> qwill_contracts::Outcome<Vec<u8>> {
    run(state, Nft::dispatch, who, input)
}

fn mint(state: &mut State, to: Address, uri: &str) -> u64 {
    let out = n(
        state,
        ADMIN,
        &Writer::new()
            .byte(nft::MINT)
            .address(to)
            .bytes(uri.as_bytes())
            .finish(),
    );
    Reader::new(&out.result.expect("minted")).number().unwrap()
}

fn owner_of(state: &mut State, id: u64) -> Result<Address, Error> {
    let out = n(
        state,
        RUE,
        &Writer::new().byte(nft::OWNER_OF).number(id).finish(),
    );
    out.result.map(|b| Reader::new(&b).address().unwrap())
}

fn balance(state: &mut State, who: Address) -> u128 {
    let out = n(
        state,
        RUE,
        &Writer::new().byte(nft::BALANCE_OF).address(who).finish(),
    );
    Reader::new(&out.result.unwrap()).amount().unwrap()
}

fn transfer_from(from: Address, to: Address, id: u64) -> Vec<u8> {
    Writer::new()
        .byte(nft::TRANSFER_FROM)
        .address(from)
        .address(to)
        .number(id)
        .finish()
}

#[test]
fn minting_numbers_tokens_from_one_and_records_owner_and_uri() {
    let mut s = nft_state();
    let first = n(
        &mut s,
        ADMIN,
        &Writer::new()
            .byte(nft::MINT)
            .address(MINA)
            .bytes(b"ipfs://cat-1")
            .finish(),
    );
    assert_eq!(Reader::new(&first.result.unwrap()).number().unwrap(), 1);
    assert_eq!(
        first.events,
        vec![Event::NftTransfer {
            from: Address::ZERO,
            to: MINA,
            id: 1
        }]
    );
    assert_eq!(mint(&mut s, MINA, "ipfs://cat-2"), 2);
    assert_eq!(owner_of(&mut s, 1), Ok(MINA));
    assert_eq!(balance(&mut s, MINA), 2);
    let uri = n(
        &mut s,
        RUE,
        &Writer::new().byte(nft::TOKEN_URI).number(2).finish(),
    );
    assert_eq!(
        Reader::new(&uri.result.unwrap()).bytes().unwrap(),
        b"ipfs://cat-2"
    );
    let total = n(&mut s, RUE, &[nft::TOTAL_SUPPLY]).result.unwrap();
    assert_eq!(Reader::new(&total).amount().unwrap(), 2);
    let name = n(&mut s, RUE, &[nft::NAME]).result.unwrap();
    assert_eq!(Reader::new(&name).bytes().unwrap(), b"Moon Cats");
    assert_eq!(owner_of(&mut s, 3), Err(Error::NoSuchToken));
}

#[test]
fn only_minters_mint_and_the_admin_chooses_them() {
    let mut s = nft_state();
    let ask = Writer::new()
        .byte(nft::MINT)
        .address(MINA)
        .bytes(b"https://x/1")
        .finish();
    assert!(matches!(
        n(&mut s, MINA, &ask).result,
        Err(Error::MissingRole { .. })
    ));
    let grant = Writer::new()
        .byte(nft::SET_MINTER)
        .address(MINA)
        .byte(1)
        .finish();
    assert!(matches!(
        n(&mut s, RUE, &grant).result,
        Err(Error::MissingRole { .. })
    ));
    n(&mut s, ADMIN, &grant).result.unwrap();
    n(&mut s, MINA, &ask).result.unwrap();
}

#[test]
fn bad_uris_are_refused() {
    let mut s = nft_state();
    for uri in [
        Vec::new(),
        vec![b'a'; MAX_NFT_URI_LEN + 1],
        b"https://x/\n".to_vec(),
        vec![0xff, 0xfe],
    ] {
        let ask = Writer::new()
            .byte(nft::MINT)
            .address(MINA)
            .bytes(&uri)
            .finish();
        assert_eq!(n(&mut s, ADMIN, &ask).result, Err(Error::BadInput));
    }
}

#[test]
fn the_owner_moves_a_token_and_nobody_else_can() {
    let mut s = nft_state();
    let id = mint(&mut s, MINA, "ipfs://a");
    assert_eq!(
        n(&mut s, RUE, &transfer_from(MINA, RUE, id)).result,
        Err(Error::NotApproved)
    );
    let moved = n(
        &mut s,
        MINA,
        &Writer::new()
            .byte(nft::TRANSFER)
            .address(RUE)
            .number(id)
            .finish(),
    );
    moved.result.unwrap();
    assert_eq!(
        moved.events,
        vec![Event::NftTransfer {
            from: MINA,
            to: RUE,
            id
        }]
    );
    assert_eq!(owner_of(&mut s, id), Ok(RUE));
    assert_eq!((balance(&mut s, MINA), balance(&mut s, RUE)), (0, 1));
    // `from` must be the owner, even for the owner's own call.
    assert_eq!(
        n(&mut s, MINA, &transfer_from(MINA, RUE, id)).result,
        Err(Error::NotApproved)
    );
    // Never to nobody: that is what burning is for.
    assert_eq!(
        n(&mut s, RUE, &transfer_from(RUE, Address::ZERO, id)).result,
        Err(Error::ZeroAddress)
    );
}

#[test]
fn an_approval_is_good_for_one_move() {
    let mut s = nft_state();
    let id = mint(&mut s, MINA, "ipfs://a");
    let approve = Writer::new()
        .byte(nft::APPROVE)
        .address(MARKET)
        .number(id)
        .finish();
    assert_eq!(n(&mut s, RUE, &approve).result, Err(Error::NotApproved));
    let done = n(&mut s, MINA, &approve);
    assert_eq!(
        done.events,
        vec![Event::NftApproval {
            owner: MINA,
            approved: MARKET,
            id
        }]
    );
    n(&mut s, MARKET, &transfer_from(MINA, RUE, id))
        .result
        .unwrap();
    assert_eq!(owner_of(&mut s, id), Ok(RUE));
    // The approval went with the move.
    let approved = n(
        &mut s,
        RUE,
        &Writer::new().byte(nft::GET_APPROVED).number(id).finish(),
    );
    assert_eq!(
        Reader::new(&approved.result.unwrap()).address().unwrap(),
        Address::ZERO
    );
    assert_eq!(
        n(&mut s, MARKET, &transfer_from(RUE, MINA, id)).result,
        Err(Error::NotApproved)
    );
}

#[test]
fn an_operator_moves_all_of_an_owners_tokens_until_stopped() {
    let mut s = nft_state();
    let a = mint(&mut s, MINA, "ipfs://a");
    let b = mint(&mut s, MINA, "ipfs://b");
    let set = |on: u8| {
        Writer::new()
            .byte(nft::SET_APPROVAL_FOR_ALL)
            .address(MARKET)
            .byte(on)
            .finish()
    };
    let done = n(&mut s, MINA, &set(1));
    assert_eq!(
        done.events,
        vec![Event::ApprovalForAll {
            owner: MINA,
            operator: MARKET,
            approved: true
        }]
    );
    n(&mut s, MARKET, &transfer_from(MINA, RUE, a))
        .result
        .unwrap();
    // An operator may also hand out single approvals.
    let approve = Writer::new()
        .byte(nft::APPROVE)
        .address(RUE)
        .number(b)
        .finish();
    n(&mut s, MARKET, &approve).result.unwrap();
    n(&mut s, MINA, &set(0)).result.unwrap();
    assert_eq!(
        n(&mut s, MARKET, &transfer_from(MINA, RUE, b)).result,
        Err(Error::NotApproved)
    );
    // Not an operator of yourself; a bad flag byte is bad input.
    let selfish = Writer::new()
        .byte(nft::SET_APPROVAL_FOR_ALL)
        .address(MINA)
        .byte(1)
        .finish();
    assert_eq!(n(&mut s, MINA, &selfish).result, Err(Error::BadInput));
    let odd = Writer::new()
        .byte(nft::SET_APPROVAL_FOR_ALL)
        .address(MARKET)
        .byte(2)
        .finish();
    assert_eq!(n(&mut s, MINA, &odd).result, Err(Error::BadInput));
}

#[test]
fn burning_destroys_a_token_and_its_number_is_never_reused() {
    let mut s = nft_state();
    let id = mint(&mut s, MINA, "ipfs://a");
    let burn = Writer::new().byte(nft::BURN).number(id).finish();
    assert_eq!(n(&mut s, RUE, &burn).result, Err(Error::NotApproved));
    let done = n(&mut s, MINA, &burn);
    assert_eq!(
        done.events,
        vec![Event::NftTransfer {
            from: MINA,
            to: Address::ZERO,
            id
        }]
    );
    assert_eq!(owner_of(&mut s, id), Err(Error::NoSuchToken));
    assert_eq!(balance(&mut s, MINA), 0);
    assert_eq!(mint(&mut s, MINA, "ipfs://b"), id + 1);
    let minted = n(&mut s, RUE, &[nft::MINTED]).result.unwrap();
    assert_eq!(Reader::new(&minted).number().unwrap(), 2);
    let total = n(&mut s, RUE, &[nft::TOTAL_SUPPLY]).result.unwrap();
    assert_eq!(Reader::new(&total).amount().unwrap(), 1);
}

#[test]
fn a_collection_needs_a_proper_name_and_is_set_up_once() {
    let mut s = State::default();
    let bad = Writer::new()
        .byte(nft::DEPLOY)
        .address(ADMIN)
        .bytes(b"Cats")
        .bytes(b"C-T")
        .finish();
    assert_eq!(
        s.call(ADMIN, 0, GAS, |ctx| Nft::dispatch(ctx, &bad)).result,
        Err(Error::BadInput)
    );
    let mut s = nft_state();
    let again = Writer::new()
        .byte(nft::DEPLOY)
        .address(RUE)
        .bytes(b"Mine")
        .bytes(b"MINE")
        .finish();
    assert_eq!(
        n(&mut s, RUE, &again).result,
        Err(Error::AlreadyInitialized)
    );
}

// ── Editions ────────────────────────────────────────────────────────────

fn ed_state() -> State {
    deployed(Editions::dispatch, ed::DEPLOY)
}

fn e(state: &mut State, who: Address, input: &[u8]) -> qwill_contracts::Outcome<Vec<u8>> {
    run(state, Editions::dispatch, who, input)
}

fn create(state: &mut State, uri: &str) -> u64 {
    let out = e(
        state,
        ADMIN,
        &Writer::new()
            .byte(ed::CREATE)
            .bytes(uri.as_bytes())
            .finish(),
    );
    Reader::new(&out.result.expect("created")).number().unwrap()
}

fn ed_mint(state: &mut State, to: Address, id: u64, amount: u128) {
    e(
        state,
        ADMIN,
        &Writer::new()
            .byte(ed::MINT)
            .address(to)
            .number(id)
            .amount(amount)
            .finish(),
    )
    .result
    .expect("minted");
}

fn copies(state: &mut State, who: Address, id: u64) -> u128 {
    let out = e(
        state,
        RUE,
        &Writer::new()
            .byte(ed::BALANCE_OF)
            .address(who)
            .number(id)
            .finish(),
    );
    Reader::new(&out.result.unwrap()).amount().unwrap()
}

fn ed_move(from: Address, to: Address, id: u64, amount: u128) -> Vec<u8> {
    Writer::new()
        .byte(ed::TRANSFER_FROM)
        .address(from)
        .address(to)
        .number(id)
        .amount(amount)
        .finish()
}

#[test]
fn an_edition_is_created_then_minted_in_copies() {
    let mut s = ed_state();
    let made = e(
        &mut s,
        ADMIN,
        &Writer::new()
            .byte(ed::CREATE)
            .bytes(b"ipfs://poster")
            .finish(),
    );
    assert_eq!(made.events, vec![Event::UriSet { id: 1 }]);
    // An edition that was never created has no copies to mint.
    let early = Writer::new()
        .byte(ed::MINT)
        .address(MINA)
        .number(2)
        .amount(5)
        .finish();
    assert_eq!(e(&mut s, ADMIN, &early).result, Err(Error::NoSuchToken));
    let minted = e(
        &mut s,
        ADMIN,
        &Writer::new()
            .byte(ed::MINT)
            .address(MINA)
            .number(1)
            .amount(100)
            .finish(),
    );
    assert_eq!(
        minted.events,
        vec![Event::EditionTransfer {
            operator: ADMIN,
            from: Address::ZERO,
            to: MINA,
            id: 1,
            amount: 100
        }]
    );
    assert_eq!(copies(&mut s, MINA, 1), 100);
    let supply = e(
        &mut s,
        RUE,
        &Writer::new().byte(ed::TOTAL_SUPPLY).number(1).finish(),
    );
    assert_eq!(Reader::new(&supply.result.unwrap()).amount().unwrap(), 100);
    let uri = e(&mut s, RUE, &Writer::new().byte(ed::URI).number(1).finish());
    assert_eq!(
        Reader::new(&uri.result.unwrap()).bytes().unwrap(),
        b"ipfs://poster"
    );
    let count = e(&mut s, RUE, &[ed::EDITIONS]).result.unwrap();
    assert_eq!(Reader::new(&count).number().unwrap(), 1);
}

#[test]
fn copies_move_by_their_owner_or_an_operator() {
    let mut s = ed_state();
    let id = create(&mut s, "ipfs://p");
    ed_mint(&mut s, MINA, id, 10);
    assert_eq!(
        e(&mut s, RUE, &ed_move(MINA, RUE, id, 1)).result,
        Err(Error::NotApproved)
    );
    e(&mut s, MINA, &ed_move(MINA, RUE, id, 4)).result.unwrap();
    assert_eq!((copies(&mut s, MINA, id), copies(&mut s, RUE, id)), (6, 4));
    assert_eq!(
        e(&mut s, MINA, &ed_move(MINA, RUE, id, 7)).result,
        Err(Error::InsufficientBalance { have: 6, need: 7 })
    );
    let operator = Writer::new()
        .byte(ed::SET_APPROVAL_FOR_ALL)
        .address(MARKET)
        .byte(1)
        .finish();
    e(&mut s, MINA, &operator).result.unwrap();
    let moved = e(&mut s, MARKET, &ed_move(MINA, RUE, id, 6));
    assert_eq!(
        moved.events,
        vec![Event::EditionTransfer {
            operator: MARKET,
            from: MINA,
            to: RUE,
            id,
            amount: 6
        }]
    );
    assert_eq!(copies(&mut s, RUE, id), 10);
}

#[test]
fn a_batch_moves_all_or_nothing() {
    let mut s = ed_state();
    let a = create(&mut s, "ipfs://a");
    let b = create(&mut s, "ipfs://b");
    ed_mint(&mut s, MINA, a, 5);
    ed_mint(&mut s, MINA, b, 1);
    let batch = |items: &[(u64, u128)]| {
        let mut w = Writer::new()
            .byte(ed::BATCH_TRANSFER_FROM)
            .address(MINA)
            .address(RUE)
            .number(items.len() as u64);
        for (id, amount) in items {
            w = w.number(*id).amount(*amount);
        }
        w.finish()
    };
    // The second item is short: nothing moves.
    let failed = e(&mut s, MINA, &batch(&[(a, 2), (b, 2)]));
    assert!(failed.result.is_err());
    assert_eq!((copies(&mut s, MINA, a), copies(&mut s, RUE, a)), (5, 0));
    let done = e(&mut s, MINA, &batch(&[(a, 2), (b, 1)]));
    done.result.unwrap();
    assert_eq!(done.events.len(), 2);
    assert_eq!((copies(&mut s, RUE, a), copies(&mut s, RUE, b)), (2, 1));
    let too_many: Vec<(u64, u128)> = (0..=MAX_EDITIONS_BATCH).map(|_| (a, 0)).collect();
    assert_eq!(
        e(&mut s, MINA, &batch(&too_many)).result,
        Err(Error::BadInput)
    );
    // Balances of several at once.
    let ask = Writer::new()
        .byte(ed::BALANCE_OF_BATCH)
        .number(2)
        .address(RUE)
        .number(a)
        .address(MINA)
        .number(a)
        .finish();
    let out = e(&mut s, RUE, &ask).result.unwrap();
    let mut r = Reader::new(&out);
    assert_eq!((r.amount().unwrap(), r.amount().unwrap()), (2, 3));
}

#[test]
fn burning_copies_lowers_the_supply() {
    let mut s = ed_state();
    let id = create(&mut s, "ipfs://p");
    ed_mint(&mut s, MINA, id, 3);
    let burn = Writer::new()
        .byte(ed::BURN)
        .address(MINA)
        .number(id)
        .amount(2)
        .finish();
    assert_eq!(e(&mut s, RUE, &burn).result, Err(Error::NotApproved));
    let done = e(&mut s, MINA, &burn);
    assert_eq!(
        done.events,
        vec![Event::EditionTransfer {
            operator: MINA,
            from: MINA,
            to: Address::ZERO,
            id,
            amount: 2
        }]
    );
    let supply = e(
        &mut s,
        RUE,
        &Writer::new().byte(ed::TOTAL_SUPPLY).number(id).finish(),
    );
    assert_eq!(Reader::new(&supply.result.unwrap()).amount().unwrap(), 1);
}

#[test]
fn the_new_events_survive_the_byte_encoding() {
    for event in [
        Event::NftTransfer {
            from: MINA,
            to: RUE,
            id: 7,
        },
        Event::NftApproval {
            owner: MINA,
            approved: MARKET,
            id: 7,
        },
        Event::ApprovalForAll {
            owner: MINA,
            operator: MARKET,
            approved: true,
        },
        Event::EditionTransfer {
            operator: MARKET,
            from: MINA,
            to: RUE,
            id: 3,
            amount: 1 << 100,
        },
        Event::UriSet { id: 9 },
    ] {
        assert_eq!(Event::decode(&event.encode()), Ok(event));
    }
    // A flag byte other than 0 or 1 does not decode.
    let mut odd = Event::ApprovalForAll {
        owner: MINA,
        operator: MARKET,
        approved: true,
    }
    .encode();
    *odd.last_mut().unwrap() = 2;
    assert_eq!(Event::decode(&odd), Err(Error::BadInput));
}
