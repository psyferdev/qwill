//! A journal played again builds the same chain.
//!
//! Dev notes: the test runs a busy devnet (wallets, the faucet, transfers, a
//! space, a vote-key rotation, a seat given up, the demo traffic and a flaky
//! validator), keeps every input it records, writes and reads them through the
//! text format, and replays them into a fresh devnet. Balances, nonces, seats
//! and contracts must match exactly, and every transaction that came from outside
//! must keep its id and its place.

use qwill_chain::journal::{config_line, parse, HEADER};
use qwill_chain::{spaces_address, Body, Coin, Config, Devnet, Hash, SlotResult, TxKind};
use qwill_contracts::{space_method, Writer};
use std::collections::BTreeSet;

fn busy() -> Config {
    Config {
        // Five, so one can leave without going under the minimum.
        validators: 5,
        traffic: true,
        flaky: true,
        unbond_epochs: 0,
        ..Config::default()
    }
}

/// Plays `n` slots and keeps the id of every landed transaction that is not
/// a vote-key announcement (those are made fresh on a replay).
fn play(net: &mut Devnet, n: usize, ids: &mut Vec<Hash>) {
    for _ in 0..n {
        if let SlotResult::Finalized(done) = net.step().result {
            ids.extend(
                done.txs
                    .iter()
                    .filter(|tx| tx.kind != TxKind::Announce)
                    .map(|tx| tx.id),
            );
        }
    }
}

/// Everything about the chain that a user could see.
fn fingerprint(net: &Devnet) -> String {
    let chain = net.chain();
    // The head's time too: a replay must give every block the time it had.
    // And the head block's id: with the node's own transactions replayed as
    // their recorded bytes, every block id comes out the same (QW-34).
    let mut out = format!(
        "slot {} time {} head {:?}\n",
        chain.next_slot(),
        chain.head_time_ms(),
        chain.head()
    );
    let mut who: BTreeSet<_> = net.accounts().iter().map(|(_, a)| *a).collect();
    who.extend(net.wallets().iter().map(|(_, a)| *a));
    who.extend(chain.ledger.holders(Coin::Native).iter().map(|(a, _)| *a));
    for address in who {
        out.push_str(&format!(
            "{address} balance={} nonce={} seat={:?}\n",
            chain.ledger.balance(address),
            chain.ledger.nonce(address),
            chain.seats.get(address),
        ));
    }
    for (contract, code, entries) in chain.contracts.list() {
        out.push_str(&format!("contract {contract} {code:?} {entries}\n"));
    }
    out
}

#[test]
fn a_replayed_journal_builds_the_same_chain() {
    let config = busy();
    let mut net = Devnet::new(&config).unwrap();
    let mut first = Vec::new();
    let mut journal = Vec::new();

    play(&mut net, 5, &mut first);
    net.create_wallet("mina").unwrap();
    let mina = net.address_of("mina").unwrap();
    net.faucet(mina).unwrap();
    // A call that fails changes nothing, so it records nothing.
    assert!(net.create_wallet("mina").is_err());
    assert!(net.faucet(mina).is_err(), "the cooldown holds");
    journal.extend(net.take_inputs());

    play(&mut net, 3, &mut first);
    net.submit_as(
        "mina",
        Body::Transfer {
            coin: Coin::Native,
            to: net.address_of("alice").unwrap(),
            amount: 1_000,
        },
    )
    .unwrap();
    net.submit_as(
        "alice",
        Body::Call {
            contract: spaces_address(),
            gas_limit: 100_000,
            input: Writer::new()
                .byte(space_method::CREATE)
                .bytes(b"journal")
                .bytes(b"<p>still here</p>")
                .bytes(b"")
                .bytes(b"")
                .finish(),
        },
    )
    .unwrap();
    assert!(net.rotate("bob").unwrap());
    net.leave("carol").unwrap();
    journal.extend(net.take_inputs());

    play(&mut net, 40, &mut first);
    journal.extend(net.take_inputs());
    assert!(
        first.len() > 20,
        "the run was busy: {} transactions",
        first.len()
    );

    // Through the text format and back.
    let text = format!(
        "{HEADER}\n{}\n{}\n",
        config_line(&config),
        journal
            .iter()
            .map(|i| i.to_line())
            .collect::<Vec<_>>()
            .join("\n")
    );
    let (read_config, inputs) = parse(&text).unwrap();
    assert_eq!(inputs, journal, "the text format loses nothing");

    let mut again = Devnet::new(&read_config).unwrap();
    let mut second = Vec::new();
    for input in &inputs {
        if let Some(report) = again.replay(input).unwrap() {
            if let SlotResult::Finalized(done) = report.result {
                second.extend(
                    done.txs
                        .iter()
                        .filter(|tx| tx.kind != TxKind::Announce)
                        .map(|tx| tx.id),
                );
            }
        }
    }

    assert_eq!(fingerprint(&again), fingerprint(&net));
    assert_eq!(
        second, first,
        "every transaction keeps its id and its place, the node's own too"
    );
    // Transactions that came from outside are in the journal as their exact
    // bytes (`T` lines); the node's own (demo traffic, faucet payments,
    // announcements) as `X` lines, used in place of signing again.
    let outside: Vec<Hash> = journal
        .iter()
        .filter_map(|input| match input {
            qwill_chain::Input::Tx(bytes) => Some(qwill_chain::Tx::decode(bytes).unwrap().id()),
            _ => None,
        })
        .collect();
    assert_eq!(
        outside.len(),
        3,
        "mina's transfer, alice's space, carol's leave"
    );
    for id in &outside {
        let place = |ids: &[Hash]| ids.iter().position(|x| x == id);
        assert!(place(&first).is_some(), "it landed the first time");
        assert_eq!(place(&first), place(&second), "same id, same place");
    }
    assert!(
        again.take_inputs().is_empty(),
        "a replay writes nothing new"
    );
}

#[test]
fn a_journal_that_disagrees_with_the_chain_stops_the_replay() {
    let mut net = Devnet::new(&busy()).unwrap();
    net.create_wallet("mina").unwrap();
    let inputs = net.take_inputs();
    let mut again = Devnet::new(&busy()).unwrap();
    again.replay(&inputs[0]).unwrap();
    // The same wallet twice cannot have happened.
    assert!(again.replay(&inputs[0]).is_err());
}

#[test]
fn a_journal_whose_signed_line_does_not_match_is_refused() {
    let config = busy();
    let mut net = Devnet::new(&config).unwrap();
    for _ in 0..4 {
        net.step();
    }
    let journal = net.take_inputs();
    assert!(
        !journal
            .iter()
            .any(|i| matches!(i, qwill_chain::Input::Signed(_))),
        "the node's keys sign deterministically, so nothing is recorded"
    );
    // An older journal could carry the node's own transactions (`X` lines).
    // One that is not what the node makes at that point is refused.
    let mut stranger = qwill_chain::Wallet::new("stranger", &[9; 32]).unwrap();
    let foreign = stranger
        .sign_tx(
            net.chain().chain_id(),
            0,
            Body::Transfer {
                coin: Coin::Native,
                to: net.address_of("alice").unwrap(),
                amount: 1,
            },
        )
        .unwrap();
    let mut tampered = journal.clone();
    let second_step = tampered
        .iter()
        .enumerate()
        .filter(|(_, i)| matches!(i, qwill_chain::Input::Step { .. }))
        .nth(1)
        .map(|(n, _)| n)
        .unwrap();
    tampered.insert(
        second_step,
        qwill_chain::Input::Signed(qwill_chain::Tx::Signed(foreign).encode()),
    );

    let mut again = Devnet::new(&config).unwrap();
    let refused = tampered.iter().any(|input| again.replay(input).is_err());
    assert!(refused, "a mismatched signed line is refused");
}
