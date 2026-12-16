//! Transactions that were signed somewhere else: a wallet on the user's own
//! device builds the bytes, the node decodes, checks and queues them.
//! If these fail, real wallets (and the MetaMask Snap) cannot send anything.

use qwill_chain::{
    Body, Coin, Config, Devnet, Error, Network, SignedTx, Tx, Wallet, COIN_UNIT, FAUCET_AMOUNT,
    FEE_BASE,
};
use qwill_contracts::Address;

fn net(network: Network) -> Devnet {
    Devnet::new(&Config {
        flaky: false,
        traffic: false,
        network,
        ..Config::default()
    })
    .expect("devnet starts")
}

fn play(net: &mut Devnet, slots: u64) {
    for _ in 0..slots {
        net.step();
    }
}

fn wallet() -> Wallet {
    Wallet::new("outside", &[7u8; 32]).expect("wallet")
}

/// The chain these transactions are for: `network`, one fixed genesis.
fn on(network: Network) -> qwill_chain::ChainId {
    qwill_chain::ChainId::new(network, [0x5a; 32])
}

fn sign(w: &mut Wallet, chain: qwill_chain::ChainId, nonce: u64, body: Body) -> SignedTx {
    w.sign_tx(chain, nonce, body).expect("signs")
}

/// `net`'s own network on `net`'s genesis.
fn chain_of(net: &Devnet) -> qwill_chain::ChainId {
    net.chain().chain_id()
}

/// Another network, same genesis id: what a wrong-network signature names.
fn other_network(net: &Devnet, network: Network) -> qwill_chain::ChainId {
    qwill_chain::ChainId::new(network, net.chain().chain_id().genesis)
}

fn bodies() -> Vec<Body> {
    vec![
        Body::Transfer {
            coin: Coin::Native,
            to: Address([1; 20]),
            amount: 5,
        },
        Body::Transfer {
            coin: Coin::Native,
            to: Address([2; 20]),
            amount: 123 * COIN_UNIT,
        },
        Body::Call {
            contract: Address([3; 20]),
            gas_limit: 50_000,
            input: vec![1, 2, 3, 4],
        },
        Body::Leave,
        Body::Deploy {
            salt: 9,
            gas_limit: 90_000,
            code: vec![0, 97, 115, 109],
            init: vec![],
        },
    ]
}

// ── Decoding ────────────────────────────────────────────────────────────
#[test]
fn every_kind_of_transaction_survives_a_round_trip() {
    let mut w = wallet();
    for (nonce, body) in bodies().into_iter().enumerate() {
        let tx = Tx::Signed(sign(&mut w, on(Network::Testnet), nonce as u64, body));
        assert_eq!(Tx::decode(&tx.encode()).unwrap(), tx);
    }
    let announce = Tx::Announce(vec![9; 40]);
    assert_eq!(Tx::decode(&announce.encode()).unwrap(), announce);
}

#[test]
fn a_decoded_transaction_still_verifies() {
    let mut w = wallet();
    let body = bodies().remove(0);
    let bytes = Tx::Signed(sign(&mut w, on(Network::Testnet), 0, body)).encode();
    let Tx::Signed(back) = Tx::decode(&bytes).unwrap() else {
        panic!("a signed transaction");
    };
    assert_eq!(back.sender(on(Network::Testnet)).unwrap(), w.address);
    // The same bytes are not a valid mainnet transaction, nor one on another
    // testnet (a reset, or another node's chain; QW-11).
    assert!(back.sender(on(Network::Mainnet)).is_err());
    assert!(back
        .sender(qwill_chain::ChainId::new(Network::Testnet, [0x5b; 32]))
        .is_err());
}

#[test]
fn damaged_input_is_an_error_not_a_panic() {
    let mut w = wallet();
    let bytes = Tx::Signed(sign(&mut w, on(Network::Testnet), 0, bodies().remove(0))).encode();
    // Every shorter prefix fails.
    for cut in 0..bytes.len() {
        assert!(Tx::decode(&bytes[..cut]).is_err(), "prefix of {cut} bytes");
    }
    // Extra bytes at the end fail.
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(matches!(Tx::decode(&longer), Err(Error::Malformed(_))));
    // An unknown tag, kind or coin fails.
    for (at, value) in [(0usize, 7u8), (9, 9), (10, 9)] {
        let mut bad = bytes.clone();
        bad[at] = value;
        assert!(Tx::decode(&bad).is_err(), "byte {at} = {value}");
    }
    assert!(Tx::decode(&[]).is_err());
}

#[test]
fn a_huge_claimed_length_costs_nothing() {
    // Tag 0 (signed), nonce, kind 1 (call), contract, gas, then an input length of 4 GiB - 1.
    let mut bytes = vec![0u8];
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.push(1);
    bytes.extend_from_slice(&[0u8; 20]);
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(Tx::decode(&bytes), Err(Error::Malformed(_))));
}

// ── Submitting ──────────────────────────────────────────────────────────
/// Gives the outside wallet its faucet payment and waits for it to land.
fn funded(net: &mut Devnet, w: &Wallet) {
    net.faucet(w.address).expect("faucet pays");
    play(net, 3);
    assert_eq!(net.chain().ledger.balance(w.address), FAUCET_AMOUNT);
}

#[test]
fn a_wallet_outside_the_node_can_send() {
    let mut net = net(Network::Testnet);
    let mut w = wallet();
    funded(&mut net, &w);
    let to = net.address_of("bob").unwrap();
    let before = net.chain().ledger.balance(to);

    let tx = sign(
        &mut w,
        chain_of(&net),
        0,
        Body::Transfer {
            coin: Coin::Native,
            to,
            amount: 40,
        },
    );
    // It goes in as plain bytes, as it would over HTTP.
    let decoded = Tx::decode(&Tx::Signed(tx).encode()).unwrap();
    assert_eq!(net.submit_raw(decoded).unwrap(), w.address);
    play(&mut net, 2);

    // The amount, and a plain transfer's fee: the base fee.
    assert_eq!(
        net.chain().ledger.balance(w.address),
        FAUCET_AMOUNT - 40 - FEE_BASE
    );
    assert!(net.chain().ledger.balance(to) >= before + 40);
    assert_eq!(net.chain().ledger.nonce(w.address), 1);
}

#[test]
fn several_can_wait_at_once_when_numbered_in_order() {
    let mut net = net(Network::Testnet);
    let mut w = wallet();
    funded(&mut net, &w);
    let to = net.address_of("bob").unwrap();
    for nonce in 0..3 {
        let body = Body::Transfer {
            coin: Coin::Native,
            to,
            amount: 1,
        };
        assert_eq!(net.next_nonce_of(w.address), nonce);
        net.submit_raw(Tx::Signed(sign(&mut w, chain_of(&net), nonce, body)))
            .unwrap();
    }
    play(&mut net, 2);
    assert_eq!(net.chain().ledger.nonce(w.address), 3);
}

#[test]
fn the_wrong_number_the_wrong_network_and_no_coins_are_refused() {
    let mut net = net(Network::Testnet);
    let mut w = wallet();
    let to = net.address_of("bob").unwrap();
    let send = || Body::Transfer {
        coin: Coin::Native,
        to,
        amount: 1,
    };

    // No coins yet, so not even the fee can be covered.
    let tx = Tx::Signed(sign(&mut w, chain_of(&net), 0, send()));
    assert!(matches!(
        net.submit_raw(tx),
        Err(Error::CannotPayFee { .. })
    ));

    funded(&mut net, &w);
    // The wrong transaction number.
    let tx = Tx::Signed(sign(&mut w, chain_of(&net), 5, send()));
    assert!(matches!(
        net.submit_raw(tx),
        Err(Error::BadNonce {
            expected: 0,
            got: 5
        })
    ));
    // Signed for the other network.
    let tx = Tx::Signed(sign(
        &mut w,
        other_network(&net, Network::Mainnet),
        0,
        send(),
    ));
    assert!(net.submit_raw(tx).is_err());
    // Signed for another testnet, such as one before a reset (QW-11).
    let tx = Tx::Signed(sign(&mut w, on(Network::Testnet), 0, send()));
    assert!(matches!(net.submit_raw(tx), Err(Error::Crypto(_))));
    // A rotation announcement is not something a wallet sends.
    assert!(net.submit_raw(Tx::Announce(vec![1, 2, 3])).is_err());
    // Nothing above was queued.
    assert_eq!(net.mempool_len(), 0);
}

#[test]
fn a_mainnet_node_takes_mainnet_signatures_only() {
    let mut net = net(Network::Mainnet);
    let mut w = wallet();
    let to = net.address_of("bob").unwrap();
    let body = Body::Transfer {
        coin: Coin::Native,
        to,
        amount: 1,
    };
    // The outside wallet holds nothing on the rehearsal, so it stops at the fee,
    // after the signature has passed. A testnet signature stops sooner.
    let ok_sig = Tx::Signed(sign(&mut w, chain_of(&net), 0, body.clone()));
    assert!(matches!(
        net.submit_raw(ok_sig),
        Err(Error::CannotPayFee { .. })
    ));
    let wrong = Tx::Signed(sign(&mut w, other_network(&net, Network::Testnet), 0, body));
    assert!(!matches!(
        net.submit_raw(wrong),
        Err(Error::CannotPayFee { .. })
    ));
}
