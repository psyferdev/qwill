//! The MetaMask Snap (`snap/`) and the Rust chain must agree on keys,
//! addresses and transaction bytes. Each side signs a transfer, writes it to
//! `tests/fixtures/`, and the other side must accept it:
//!
//! - `snap-vector.txt` is made by the Snap's TypeScript (`npm test` in `snap/`;
//!   `UPDATE_VECTORS=1` rewrites it) and checked here.
//! - `rust-vector.txt` is made here (`cargo test -p qwill-chain --test snap --
//!   --ignored make_the_rust_vector`) and checked by the Snap's tests.
//!
//! If one of these fails, a Snap-signed transaction would be refused by a
//! real node: the Snap and the chain disagree about the bytes.

use qwill_chain::{Body, ChainId, Coin, Network, SignedTx, Tx, Wallet};
use qwill_contracts::Address;
use std::collections::BTreeMap;

fn unhex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex");
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn address(text: &str) -> Address {
    Address(
        unhex(text.trim_start_matches("0x"))
            .try_into()
            .expect("20 bytes"),
    )
}

fn vector(name: &str) -> BTreeMap<String, String> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect()
}

/// The genesis id both sides sign for (`VECTOR_GENESIS` in the Snap's tests).
const GENESIS: [u8; 32] = [0xc0; 32];

/// `network` on the vectors' chain.
fn on(network: Network) -> ChainId {
    ChainId::new(network, GENESIS)
}

/// Bytes 0, 1, 2, ... 31: the seed both sides use.
fn seed() -> [u8; 32] {
    std::array::from_fn(|i| i as u8)
}

fn signed(tx: &str) -> SignedTx {
    match Tx::decode(&unhex(tx)).expect("decodes") {
        Tx::Signed(signed) => signed,
        other => panic!("expected a signed transaction, got {other:?}"),
    }
}

#[test]
fn a_transfer_signed_by_the_snap_is_accepted_by_the_chain() {
    let v = vector("snap-vector.txt");
    assert_eq!(v["seed"], hex(&seed()), "both sides must use the same seed");
    assert_eq!(
        v["genesis"],
        hex(&GENESIS),
        "both sides must sign for the same chain"
    );

    // Same seed, same key, same address.
    let wallet = Wallet::new("snap", &seed()).unwrap();
    assert_eq!(v["address"], wallet.address.to_string());

    // The testnet transfer: decodes, verifies for the testnet, says what the Snap said.
    let tx = signed(&v["tx"]);
    assert_eq!(tx.sender(on(Network::Testnet)).unwrap(), wallet.address);
    assert_eq!(tx.nonce, 3);
    assert_eq!(
        tx.body,
        Body::Transfer {
            coin: Coin::Native,
            to: address(&v["to"]),
            amount: v["amount_units"].parse().unwrap(),
        }
    );
    // The chain re-encodes it to exactly the bytes the Snap sent.
    assert_eq!(hex(&Tx::Signed(tx.clone()).encode()), v["tx"]);
    // The same bytes are not a valid transaction on the other network, nor
    // on another chain of the same network (QW-11).
    assert!(tx.sender(on(Network::Mainnet)).is_err());
    assert!(tx
        .sender(ChainId::new(Network::Testnet, [0xc1; 32]))
        .is_err());

    // The mainnet transfer verifies for mainnet only.
    let other = signed(&v["mainnet_tx"]);
    assert_eq!(other.sender(on(Network::Mainnet)).unwrap(), wallet.address);
    assert!(other.sender(on(Network::Testnet)).is_err());
    assert_eq!(other.nonce, 0);
    assert!(matches!(
        other.body,
        Body::Transfer { coin: Coin::Native, amount, .. } if amount.to_string() == v["mainnet_units"]
    ));
}

/// Writes the fixture the Snap's tests read. Run it on purpose, not in CI.
#[test]
#[ignore = "writes tests/fixtures/rust-vector.txt for the Snap's tests"]
fn make_the_rust_vector() {
    let mut wallet = Wallet::new("snap", &seed()).unwrap();
    let to = Address([0xcd; 20]);
    let amount = 250_000u128;
    let tx = wallet
        .sign_tx(
            on(Network::Testnet),
            3,
            Body::Transfer {
                coin: Coin::Native,
                to,
                amount,
            },
        )
        .unwrap();
    let text = format!(
        "seed={}\naddress={}\nnetwork=testnet\ngenesis={}\nnonce=3\ncoin=native\nto={}\namount=0.25\ntx={}\n",
        hex(&seed()),
        wallet.address,
        hex(&GENESIS),
        to,
        hex(&Tx::Signed(tx).encode()),
    );
    let path = format!(
        "{}/tests/fixtures/rust-vector.txt",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::write(path, text).unwrap();
}

/// The browser wallet signs contract calls with the same TypeScript
/// (`snap/src/qwill.ts`): `call-vector.txt` holds two of them. The chain must
/// decode each, agree on who signed it and for which network, read the very
/// call data the wallet built, and give it the same id.
#[test]
fn contract_calls_signed_by_the_browser_wallet_are_read_the_same_by_the_chain() {
    let vector = vector("call-vector.txt");
    assert_eq!(address(&vector["contract"]), qwill_chain::spaces_address());
    let expected = Wallet::new("x", &seed()).unwrap().address;
    assert_eq!(address(&vector["address"]), expected);

    for (tx, input, id, network, nonce) in [
        (
            "create_tx",
            "create_input",
            "create_id",
            Network::Testnet,
            4,
        ),
        ("set_tx", "set_input", "set_id", Network::Mainnet, 5),
    ] {
        let bytes = unhex(&vector[tx]);
        let decoded = Tx::decode(&bytes).expect("decodes");
        assert_eq!(
            format!("0x{}", hex(&decoded.id())),
            vector[id],
            "{tx}: same id"
        );
        let Tx::Signed(signed) = decoded else {
            panic!("{tx}: expected a signed transaction");
        };
        assert_eq!(
            signed.sender(on(network)).expect("the signature holds"),
            expected
        );
        let other = if network == Network::Testnet {
            Network::Mainnet
        } else {
            Network::Testnet
        };
        assert!(
            signed.sender(on(other)).is_err(),
            "{tx}: signed for one network only"
        );
        assert_eq!(signed.nonce, nonce);
        let Body::Call {
            contract,
            input: data,
            ..
        } = &signed.body
        else {
            panic!("{tx}: expected a call");
        };
        assert_eq!(*contract, qwill_chain::spaces_address());
        assert_eq!(hex(data), vector[input], "{tx}: same call data");
    }

    // A Deploy, signed the same way, reads back as the same code bytes and setup input.
    let Tx::Signed(deploy) = Tx::decode(&unhex(&vector["deploy_tx"])).expect("decodes") else {
        panic!("expected a signed deploy");
    };
    assert_eq!(deploy.sender(on(Network::Testnet)).unwrap(), expected);
    assert_eq!(
        deploy.body,
        Body::Deploy {
            salt: 9,
            gas_limit: 50_000,
            code: vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00],
            init: vec![7, 7],
        }
    );

    // The call data means what the wallet said: a space named "tree house".
    let create = unhex(&vector["create_input"]);
    let mut state = qwill_contracts::State::default();
    let caller = expected;
    state
        .call(caller, 0, 1_000_000, |ctx| {
            qwill_contracts::Spaces::dispatch(ctx, &[0])
        })
        .result
        .unwrap();
    state
        .call(caller, 1, 1_000_000, |ctx| {
            qwill_contracts::Spaces::dispatch(ctx, &create)
        })
        .result
        .expect("the contract accepts it");
    let info = state
        .view(|ctx| qwill_contracts::Spaces::info(ctx, 1))
        .unwrap();
    assert_eq!(info.name, b"tree house");
    assert_eq!(info.owner, caller);
}

/// A call carrying coins, and a message signed for a contract, both made by
/// the wallet code (`encodeCallWithBody`, `signContractMessage`): the chain
/// reads the coins the same, and `ctx.verify` names the same signer.
#[test]
fn calls_with_coins_and_contract_messages_from_the_wallet_are_read_the_same() {
    use qwill_contracts::Backend;
    let vector = vector("call-vector.txt");
    let expected = Wallet::new("x", &seed()).unwrap().address;

    let Tx::Signed(signed) = Tx::decode(&unhex(&vector["callwith_tx"])).expect("decodes") else {
        panic!("expected a signed transaction");
    };
    assert_eq!(signed.sender(on(Network::Testnet)).unwrap(), expected);
    let Body::CallWith {
        contract,
        gas_limit,
        value,
        input,
    } = signed.body
    else {
        panic!("expected a call with coins: {:?}", signed.body);
    };
    assert_eq!(contract, qwill_chain::spaces_address());
    assert_eq!(gas_limit, 30_000);
    assert_eq!(value, vec![(Coin::Native, 2_500_000)]);
    assert_eq!(input, vec![1, 2]);

    let mut registry = qwill_chain::Registry::default();
    registry.set_chain(on(Network::Testnet));
    let world = registry.world(None);
    let message = unhex(&vector["contract_message"]);
    let signature = unhex(&vector["contract_signature"]);
    let spaces = qwill_chain::spaces_address();
    assert_eq!(
        world.verify(&signature, &message, spaces),
        Ok(Some(expected))
    );
    assert_eq!(
        world.verify(&signature, b"another message", spaces),
        Ok(None)
    );
    // Signed for Spaces: no other contract can use it (QW-23).
    assert_eq!(
        world.verify(&signature, &message, Address([0x77; 20])),
        Ok(None)
    );
}

/// A transfer signed with fee caps by the wallet code (`signBody` with
/// `fees`): tag 3, domain `qwill/tx/v2`. The chain reads the same caps and
/// the same signer, and the caps are covered by the signature.
#[test]
fn a_transfer_with_fee_caps_from_the_wallet_is_read_the_same() {
    let v = vector("fee-vector.txt");
    let bytes = unhex(&v["tx"]);
    assert_eq!(bytes[0], 3, "a priced transaction");
    let signed = signed(&v["tx"]);
    let caps = signed.fees.expect("fee caps");
    assert_eq!(caps.max_fee_per_gas.to_string(), v["max_fee_per_gas"]);
    assert_eq!(caps.tip_per_gas.to_string(), v["tip_per_gas"]);
    assert_eq!(signed.nonce, 9);
    let Body::Transfer { coin, to, amount } = signed.body.clone() else {
        panic!("expected a transfer: {:?}", signed.body);
    };
    assert_eq!(coin, Coin::Native);
    assert_eq!(to, Address([0xcd; 20]));
    assert_eq!(amount.to_string(), v["amount_units"]);
    let expected = Wallet::new("x", &seed()).unwrap().address;
    assert_eq!(signed.sender(on(Network::Testnet)).unwrap(), expected);
    assert_eq!(format!("{expected}"), v["address"]);
    assert_eq!(
        hex(&Tx::Signed(signed.clone()).id()),
        v["id"].trim_start_matches("0x")
    );
    // Re-encoding gives the same bytes.
    assert_eq!(Tx::Signed(signed.clone()).encode(), bytes);
    // A different tip is a different message: the signature no longer fits.
    let mut raised = signed;
    raised.fees = Some(qwill_chain::FeeCaps {
        max_fee_per_gas: caps.max_fee_per_gas,
        tip_per_gas: caps.tip_per_gas + 1,
    });
    assert!(raised.sender(on(Network::Testnet)).is_err());
}
