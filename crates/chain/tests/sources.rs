//! Sources: publish a contract's source, and record who rebuilt it to the
//! same code. The chain never builds anything; it keeps the record.

use qwill_chain::{
    sources_address, tokens_address, Body, Config, Devnet, SlotResult, TxKind, TxOutcome,
};
use qwill_contracts::{
    decode_bundle, encode_bundle, sources_method as method, tokens_method, Address, Reader, Writer,
    MAX_SOURCE_BUNDLE,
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
        gas_limit: 3_000_000,
        input,
    }
}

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

fn read(net: &Devnet, input: &[u8]) -> Vec<u8> {
    let chain = net.chain();
    chain
        .contracts
        .dry_run(
            sources_address(),
            Address::ZERO,
            chain.next_slot(),
            5_000_000,
            input,
        )
        .unwrap()
        .result
        .unwrap()
}

fn files() -> Vec<(String, Vec<u8>)> {
    vec![
        ("src/main.rs".into(), b"fn main() {}\n".to_vec()),
        ("Cargo.toml".into(), b"[package]\nname = \"x\"\n".to_vec()),
        ("rust-toolchain.toml".into(), b"[toolchain]\n".to_vec()),
    ]
}

/// A token from the factory: a contract with code to publish a source for.
fn a_contract(net: &mut Devnet) -> Address {
    net.submit_as(
        "alice",
        call(
            tokens_address(),
            Writer::new()
                .byte(tokens_method::CREATE)
                .bytes(b"Src")
                .bytes(b"SRC")
                .byte(0)
                .amount(1)
                .finish(),
        ),
    )
    .unwrap();
    let TxOutcome::Ok { emitters, .. } = landed(net) else {
        panic!("no token");
    };
    emitters[0]
}

#[test]
fn a_bundle_is_canonical_and_checked() {
    let bundle = encode_bundle(&files()).unwrap();
    let back = decode_bundle(&bundle).unwrap();
    assert_eq!(back[0].0, "Cargo.toml", "sorted by path");
    let mut shuffled = files();
    shuffled.reverse();
    assert_eq!(
        encode_bundle(&shuffled).unwrap(),
        bundle,
        "order does not matter"
    );

    for bad in [
        vec![("../escape.rs".to_string(), b"x".to_vec())],
        vec![("/etc/passwd".into(), b"x".to_vec())],
        vec![("a//b".into(), b"x".to_vec())],
        vec![("a\\b".into(), b"x".to_vec())],
        vec![("a b".into(), b"x".to_vec())],
        vec![("bin".into(), vec![0xff, 0xfe])],
        vec![
            ("same".into(), b"1".to_vec()),
            ("same".into(), b"2".to_vec()),
        ],
        vec![],
        vec![("big".into(), vec![b'a'; MAX_SOURCE_BUNDLE])],
    ] {
        assert!(
            encode_bundle(&bad).is_err(),
            "{:?}",
            bad.first().map(|f| &f.0)
        );
    }
}

#[test]
fn a_source_is_published_rebuilt_and_counted() {
    let mut net = Devnet::new(&steady()).unwrap();
    let contract = a_contract(&mut net);
    let bundle = encode_bundle(&files()).unwrap();
    net.submit_as(
        "alice",
        call(
            sources_address(),
            Writer::new()
                .byte(method::PUBLISH)
                .address(contract)
                .bytes(&bundle)
                .finish(),
        ),
    )
    .unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Ok { .. }));

    let count = read(
        &net,
        &Writer::new()
            .byte(method::COUNT_FOR)
            .address(contract)
            .finish(),
    );
    assert_eq!(Reader::new(&count).number().unwrap(), 1);
    let stored = read(&net, &Writer::new().byte(method::BUNDLE).number(0).finish());
    assert_eq!(
        Reader::new(&stored).bytes().unwrap(),
        &bundle[..],
        "the bytes come back"
    );

    let code = net.chain().contracts.code_of(contract).unwrap();
    let attest = |hash: [u8; 32]| {
        call(
            sources_address(),
            Writer::new()
                .byte(method::ATTEST)
                .number(0)
                .bytes(&hash)
                .finish(),
        )
    };
    let info = |net: &Devnet| {
        let out = read(net, &Writer::new().byte(method::INFO).number(0).finish());
        let mut r = Reader::new(&out);
        let (c, _publisher) = (r.address().unwrap(), r.address().unwrap());
        assert_eq!(c, contract);
        assert_eq!(
            r.bytes().unwrap(),
            &code[..],
            "the code it was published for"
        );
        let (_slot, size) = (r.number().unwrap(), r.number().unwrap());
        assert_eq!(size, bundle.len() as u64);
        (
            r.number().unwrap(),
            r.number().unwrap(),
            r.number().unwrap(),
        )
    };

    net.submit_as("bob", attest(code)).unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Ok { .. }));
    net.submit_as("carol", attest([9; 32])).unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Ok { .. }));
    assert_eq!(info(&net), (1, 1, 2), "one match, one mismatch");

    // Carol builds again and gets it right: her newer word replaces the old.
    net.submit_as("carol", attest(code)).unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Ok { .. }));
    assert_eq!(info(&net), (2, 0, 2));

    let who = read(
        &net,
        &Writer::new()
            .byte(method::ATTESTATION)
            .number(0)
            .number(1)
            .finish(),
    );
    assert_eq!(
        Reader::new(&who).address().unwrap(),
        net.address_of("carol").unwrap()
    );
}

#[test]
fn a_source_needs_a_real_contract_and_a_good_bundle() {
    let mut net = Devnet::new(&steady()).unwrap();
    let bundle = encode_bundle(&files()).unwrap();
    // Nobody lives at this address.
    net.submit_as(
        "alice",
        call(
            sources_address(),
            Writer::new()
                .byte(method::PUBLISH)
                .address(Address([7; 20]))
                .bytes(&bundle)
                .finish(),
        ),
    )
    .unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Failed { .. }));

    let contract = a_contract(&mut net);
    let mut broken = bundle.clone();
    broken.push(0);
    net.submit_as(
        "alice",
        call(
            sources_address(),
            Writer::new()
                .byte(method::PUBLISH)
                .address(contract)
                .bytes(&broken)
                .finish(),
        ),
    )
    .unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Failed { .. }));
    // Attesting to a source that does not exist fails too.
    net.submit_as(
        "bob",
        call(
            sources_address(),
            Writer::new()
                .byte(method::ATTEST)
                .number(5)
                .bytes(&[0; 32])
                .finish(),
        ),
    )
    .unwrap();
    assert!(matches!(landed(&mut net), TxOutcome::Failed { .. }));
}

#[test]
fn a_bundle_near_the_limit_fits_in_one_transaction() {
    let mut net = Devnet::new(&steady()).unwrap();
    let contract = a_contract(&mut net);
    let big: Vec<(String, Vec<u8>)> = (0..30)
        .map(|i| (format!("src/part{i:02}.rs"), vec![b'x'; 4_200]))
        .collect();
    let bundle = encode_bundle(&big).unwrap();
    assert!(bundle.len() > 120 * 1024, "{}", bundle.len());
    net.submit_as(
        "alice",
        Body::Call {
            contract: sources_address(),
            gas_limit: qwill_chain::MAX_TX_GAS,
            input: Writer::new()
                .byte(method::PUBLISH)
                .address(contract)
                .bytes(&bundle)
                .finish(),
        },
    )
    .unwrap();
    match landed(&mut net) {
        TxOutcome::Ok { gas_used, .. } => {
            assert!(gas_used < qwill_chain::MAX_TX_GAS, "{gas_used}");
            println!("publishing {} bytes used {gas_used} gas", bundle.len());
        }
        other => panic!("{other:?}"),
    }
}
