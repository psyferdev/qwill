//! The Tokens factory: anyone makes a token in one call, and gets a real
//! token contract at its own address, with a name, symbol and decimals that
//! wallets and explorers can read.

use qwill_chain::{
    token_code_hash, tokens_address, Body, Config, Devnet, SlotResult, TxKind, TxOutcome,
};
use qwill_contracts::{method as token, tokens_method, Address, Event, Reader, Writer};

fn steady() -> Config {
    Config {
        flaky: false,
        traffic: false,
        ..Config::default()
    }
}

fn create(name: &[u8], symbol: &[u8], decimals: u8, supply: u128) -> Body {
    Body::Call {
        contract: tokens_address(),
        gas_limit: 400_000,
        input: Writer::new()
            .byte(tokens_method::CREATE)
            .bytes(name)
            .bytes(symbol)
            .byte(decimals)
            .amount(supply)
            .finish(),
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

fn read(net: &Devnet, contract: Address, input: &[u8]) -> Vec<u8> {
    let chain = net.chain();
    chain
        .contracts
        .dry_run(contract, Address::ZERO, chain.next_slot(), 1_000_000, input)
        .unwrap()
        .result
        .unwrap()
}

#[test]
fn a_token_made_in_one_call_is_a_real_contract_with_metadata() {
    let mut net = Devnet::new(&steady()).unwrap();
    let alice = net
        .submit_as("alice", create(b"Moon Coin", b"MOON", 6, 1_000_000))
        .unwrap();
    let TxOutcome::Ok {
        events, emitters, ..
    } = landed(&mut net)
    else {
        panic!("the factory call failed");
    };

    // The factory's list names it, its maker and when.
    let count = read(&net, tokens_address(), &[tokens_method::COUNT]);
    assert_eq!(Reader::new(&count).number().unwrap(), 1);
    let at = read(
        &net,
        tokens_address(),
        &Writer::new().byte(tokens_method::AT).number(0).finish(),
    );
    let mut at = Reader::new(&at);
    let moon = at.address().unwrap();
    assert_eq!(at.address().unwrap(), alice, "the caller made it");

    // It is its own contract, running the shared token code.
    let chain = net.chain();
    assert_eq!(chain.contracts.code_of(moon), Some(token_code_hash()));
    // Minting the supply emitted a Transfer from nobody, by the token.
    assert!(events.iter().zip(&emitters).any(|(e, by)| *by == moon
        && matches!(e, Event::Transfer { from, to, amount } if from.is_zero() && *to == alice && *amount == 1_000_000)));

    let text = |method| {
        let out = read(&net, moon, &[method]);
        Reader::new(&out).bytes().unwrap().to_vec()
    };
    assert_eq!(text(token::NAME), b"Moon Coin");
    assert_eq!(text(token::SYMBOL), b"MOON");
    assert_eq!(read(&net, moon, &[token::DECIMALS]), vec![6]);
    let balance = read(
        &net,
        moon,
        &Writer::new()
            .byte(token::BALANCE_OF)
            .address(alice)
            .finish(),
    );
    assert_eq!(Reader::new(&balance).amount().unwrap(), 1_000_000);

    // And it moves like any token, called directly.
    let bob = net.address_of("bob").unwrap();
    net.submit_as(
        "alice",
        Body::Call {
            contract: moon,
            gas_limit: 100_000,
            input: Writer::new()
                .byte(token::TRANSFER)
                .address(bob)
                .amount(250)
                .finish(),
        },
    )
    .unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Ok { .. }));
    let balance = read(
        &net,
        moon,
        &Writer::new().byte(token::BALANCE_OF).address(bob).finish(),
    );
    assert_eq!(Reader::new(&balance).amount().unwrap(), 250);
}

#[test]
fn two_tokens_get_two_addresses_even_with_one_name() {
    let mut net = Devnet::new(&steady()).unwrap();
    net.submit_as("alice", create(b"Same", b"SAME", 0, 1))
        .unwrap();
    net.submit_as("bob", create(b"Same", b"SAME", 0, 1))
        .unwrap();
    for _ in 0..6 {
        net.step();
    }
    let at = |i: u64| {
        let out = read(
            &net,
            tokens_address(),
            &Writer::new().byte(tokens_method::AT).number(i).finish(),
        );
        Reader::new(&out).address().unwrap()
    };
    assert_ne!(at(0), at(1));
}

#[test]
fn bad_metadata_is_refused_and_makes_nothing() {
    let mut net = Devnet::new(&steady()).unwrap();
    for (name, symbol, decimals) in [
        (&b""[..], &b"OK"[..], 0u8),
        (b"Fine", b"", 0),
        (b"Fine", b"M\xd0\x9eON", 0), // a Cyrillic O: a look-alike symbol
        (b"Fine", b"WAYTOOLONGSYMB", 0),
        (b"Bell\x07", b"OK", 0),
        (b" padded", b"OK", 0),
        (b"Fine", b"OK", 25),
        (&[b'x'; 33][..], b"OK", 0),
    ] {
        net.submit_as("alice", create(name, symbol, decimals, 1))
            .unwrap();
        assert!(
            matches!(landed(&mut net), TxOutcome::Failed { .. }),
            "{name:?} {symbol:?} {decimals}"
        );
    }
    let count = read(&net, tokens_address(), &[tokens_method::COUNT]);
    assert_eq!(Reader::new(&count).number().unwrap(), 0);
}

#[test]
fn a_token_without_stored_metadata_answers_with_its_constants() {
    // The old setup (DEPLOY) keeps working: such a token says what its code says.
    use qwill_contracts::{ManagedToken, DECIMALS, NAME, SYMBOL};
    let mut registry = qwill_chain::Registry::with_built_ins().unwrap();
    let admin = Address([1; 20]);
    let made = registry
        .deploy_native(
            admin,
            0,
            "test/old-style-token",
            ManagedToken::dispatch,
            &Writer::new()
                .byte(token::DEPLOY)
                .address(admin)
                .amount(5)
                .finish(),
            0,
            1_000_000,
        )
        .unwrap();
    let ask = |method: u8| {
        registry
            .dry_run(made.address, admin, 1, 1_000_000, &[method])
            .unwrap()
            .result
            .unwrap()
    };
    assert_eq!(
        Reader::new(&ask(token::NAME)).bytes().unwrap(),
        NAME.as_bytes()
    );
    assert_eq!(
        Reader::new(&ask(token::SYMBOL)).bytes().unwrap(),
        SYMBOL.as_bytes()
    );
    assert_eq!(ask(token::DECIMALS), vec![DECIMALS]);
}
