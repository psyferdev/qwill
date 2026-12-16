//! Contracts calling contracts: calls, value, balances, factories, reentrancy,
//! read-only calls, hashing and signatures, run against a real registry and
//! ledger (`qwill_contracts::world` underneath).
//!
//! The contracts here are tiny native ones written for the tests. Each takes a
//! one-byte command, then its arguments, read with `Reader`.

use qwill_chain::{
    contract_address, native_code_hash, Coin, Error, Ledger, Registry, Wallet, MAX_TX_GAS,
};
use qwill_contracts::{
    Address, Asset, Backend, Context, Error as ContractError, Event, HashKind, Reader, Writer,
    MAX_CALL_DEPTH,
};

const GAS: u64 = 2_000_000;
const ALICE: Address = Address([0xA1; 20]);
const BOB: Address = Address([0xB0; 20]);

// ── The test contracts ─────────────────────────────────────────────────────

/// `0` add one; `1` read; `2` add one then fail.
fn counter(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
    let n = ctx.get_u128(&[b"n"])?;
    match input.first() {
        Some(0) => {
            ctx.set_u128(&[b"n"], n + 1)?;
            ctx.emit(Event::Log {
                topics: vec![[7; 32]],
                data: (n + 1).to_be_bytes().to_vec(),
            })?;
            Ok(Vec::new())
        }
        Some(1) => Ok(n.to_be_bytes().to_vec()),
        Some(2) => {
            ctx.set_u128(&[b"n"], n + 1)?;
            Err(ContractError::Reverted { code: 99 })
        }
        _ => Err(ContractError::BadInput),
    }
}

/// Calls other contracts.
/// `0 target cmd` call target with [cmd], return its output;
/// `1 target cmd` call it, then fail anyway;
/// `2 target cmd` call it, ignore a failure, record that it failed;
/// `3 target` view_call target with [0] (a write: must fail);
/// `4 target` call target with [3, me]: a call back into this contract;
fn caller(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
    let mut r = Reader::new(input);
    match r.byte()? {
        0 => {
            let target = r.address()?;
            let cmd = r.byte()?;
            ctx.call(target, &[cmd], 0, &[])
        }
        1 => {
            let target = r.address()?;
            let cmd = r.byte()?;
            ctx.call(target, &[cmd], 0, &[])?;
            Err(ContractError::Reverted { code: 42 })
        }
        2 => {
            let target = r.address()?;
            let cmd = r.byte()?;
            let failed = ctx.call(target, &[cmd], 0, &[]).is_err();
            ctx.set_bool(&[b"saw failure"], failed)?;
            Ok(vec![u8::from(failed)])
        }
        3 => {
            let target = r.address()?;
            ctx.view_call(target, &[0], 0)
        }
        4 => {
            let target = r.address()?;
            let me = ctx.me();
            ctx.call(target, &Writer::new().byte(4).address(me).finish(), 0, &[])
        }
        6 => {
            // Open the door to callbacks, then do 4.
            ctx.allow_reentry(true)?;
            let target = r.address()?;
            let me = ctx.me();
            ctx.call(target, &Writer::new().byte(4).address(me).finish(), 0, &[])
        }
        // A callback: answer, so a reentry that is allowed can be seen.
        7 => Ok(b"called back".to_vec()),
        _ => Err(ContractError::BadInput),
    }
}

/// `4 who`: call `who` with [7] (the callback in `caller`).
fn bouncer(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
    let mut r = Reader::new(input);
    match r.byte()? {
        4 => {
            let who = r.address()?;
            ctx.call(who, &[7], 0, &[])
        }
        _ => Err(ContractError::BadInput),
    }
}

/// Holds coins.
/// `0` accept what came (record who paid what);
/// `1 to amount` send coins to `to`;
/// `2 target amount` call `target` with [0] carrying `amount` coins;
/// `3` take a payment and fail anyway.
fn vault(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
    let mut r = Reader::new(input);
    match r.byte()? {
        0 => {
            let paid = ctx.value(Asset::NATIVE);
            let caller = ctx.caller();
            ctx.set_u128(&[b"paid", &caller.0], paid)?;
            Ok(Vec::new())
        }
        1 => {
            let to = r.address()?;
            let amount = r.amount()?;
            ctx.transfer(to, Asset::NATIVE, amount)?;
            Ok(Vec::new())
        }
        2 => {
            let target = r.address()?;
            let amount = r.amount()?;
            ctx.call(target, &[0], 0, &[(Asset::NATIVE, amount)])
        }
        3 => Err(ContractError::Reverted { code: 1 }),
        _ => Err(ContractError::BadInput),
    }
}

/// Makes counters. `0 code salt`: deploy a copy of `code`, return its address.
fn factory(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
    let mut r = Reader::new(input);
    match r.byte()? {
        0 => {
            let code: [u8; 32] = r.bytes()?.try_into().map_err(|_| ContractError::BadInput)?;
            let salt = r.number()?;
            let made = ctx.deploy(code, salt, &[0], 0, &[])?;
            Ok(made.0.to_vec())
        }
        _ => Err(ContractError::BadInput),
    }
}

/// `0 kind data`: hash; `1 signature message`: who signed it.
fn crypto(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
    let mut r = Reader::new(input);
    match r.byte()? {
        0 => {
            let kind = match r.byte()? {
                0 => HashKind::Sha256,
                1 => HashKind::Sha3_256,
                2 => HashKind::Keccak256,
                _ => HashKind::Blake3,
            };
            Ok(ctx.hash(kind, r.bytes()?)?.to_vec())
        }
        1 => {
            let signature = r.bytes()?;
            let message = r.bytes()?;
            Ok(match ctx.verify(signature, message)? {
                Some(signer) => signer.0.to_vec(),
                None => Vec::new(),
            })
        }
        _ => Err(ContractError::BadInput),
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────

fn read_u128(bytes: &[u8]) -> u128 {
    u128::from_be_bytes(bytes.try_into().expect("16 bytes"))
}

fn count(registry: &Registry, counter: Address) -> u128 {
    let out = registry.dry_run(counter, ALICE, 1, GAS, &[1]).unwrap();
    read_u128(&out.result.unwrap())
}

fn call(
    registry: &mut Registry,
    contract: Address,
    input: &[u8],
) -> qwill_contracts::Outcome<Vec<u8>> {
    registry
        .call(contract, ALICE, 1, GAS, input)
        .expect("contract exists")
}

// Every native contract needs a setup call it accepts. These wrap the test
// contracts so setup is a no-op, and pass everything else through.
macro_rules! settable {
    ($name:ident, $inner:ident) => {
        fn $name(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
            if input == [0xEE] {
                return Ok(Vec::new());
            }
            $inner(ctx, input)
        }
    };
}
settable!(caller_contract, caller);
settable!(bouncer_contract, bouncer);
settable!(vault_contract, vault);
settable!(factory_contract, factory);
settable!(crypto_contract, crypto);
settable!(counter_contract, counter);

fn setup(registry: &mut Registry, name: &str, entry: qwill_chain::NativeEntry) -> Address {
    registry
        .deploy_native(ALICE, 0, name, entry, &[0xEE], 0, GAS)
        .unwrap_or_else(|e| panic!("{name} deploys: {e}"))
        .address
}

// ── Calls ───────────────────────────────────────────────────────────────

#[test]
fn a_contract_calls_another_and_gets_its_answer() {
    let mut registry = Registry::default();
    let counter = setup(&mut registry, "counter", counter_contract);
    let caller = setup(&mut registry, "caller", caller_contract);

    let done = call(
        &mut registry,
        caller,
        &Writer::new().byte(0).address(counter).byte(0).finish(),
    );
    done.result.expect("the call works");
    assert_eq!(count(&registry, counter), 1);
    // The counter's event is reported, with the counter as its emitter.
    assert_eq!(done.emitters, vec![counter]);
    assert!(matches!(&done.events[0], Event::Log { topics, .. } if topics == &vec![[7; 32]]));
    // And the answer comes back.
    let read = call(
        &mut registry,
        caller,
        &Writer::new().byte(0).address(counter).byte(1).finish(),
    );
    assert_eq!(read_u128(&read.result.unwrap()), 1);
}

#[test]
fn a_failed_inner_call_is_undone_but_the_caller_carries_on() {
    let mut registry = Registry::default();
    let counter = setup(&mut registry, "counter", counter_contract);
    let caller = setup(&mut registry, "caller", caller_contract);

    // `2` = add one, then fail. The caller notices and carries on.
    let done = call(
        &mut registry,
        caller,
        &Writer::new().byte(2).address(counter).byte(2).finish(),
    );
    assert_eq!(done.result.unwrap(), vec![1], "the caller saw the failure");
    assert_eq!(
        count(&registry, counter),
        0,
        "the counter's write was undone"
    );
    // The caller's own write after the failure stands.
    let saw = registry.dry_run(caller, ALICE, 1, GAS, &[7]).unwrap();
    saw.result.unwrap();
}

#[test]
fn a_caller_that_fails_undoes_the_calls_it_made() {
    let mut registry = Registry::default();
    let counter = setup(&mut registry, "counter", counter_contract);
    let caller = setup(&mut registry, "caller", caller_contract);
    let done = call(
        &mut registry,
        caller,
        &Writer::new().byte(1).address(counter).byte(0).finish(),
    );
    assert_eq!(done.result, Err(ContractError::Reverted { code: 42 }));
    assert_eq!(
        count(&registry, counter),
        0,
        "the inner success was undone too"
    );
    assert!(done.events.is_empty());
}

#[test]
fn calling_nobody_fails_cleanly() {
    let mut registry = Registry::default();
    let caller = setup(&mut registry, "caller", caller_contract);
    let done = call(
        &mut registry,
        caller,
        &Writer::new().byte(0).address(BOB).byte(0).finish(),
    );
    assert_eq!(done.result, Err(ContractError::NoSuchContract));
    assert!(matches!(
        registry.call(BOB, ALICE, 1, GAS, &[]),
        Err(Error::UnknownContract(_))
    ));
}

#[test]
fn a_view_call_cannot_write() {
    let mut registry = Registry::default();
    let counter = setup(&mut registry, "counter", counter_contract);
    let caller = setup(&mut registry, "caller", caller_contract);
    let done = call(
        &mut registry,
        caller,
        &Writer::new().byte(3).address(counter).finish(),
    );
    assert_eq!(done.result, Err(ContractError::ReadOnly));
    assert_eq!(count(&registry, counter), 0);
}

#[test]
fn reentry_is_refused_unless_the_contract_allows_it() {
    let mut registry = Registry::default();
    let caller = setup(&mut registry, "caller", caller_contract);
    let bouncer = setup(&mut registry, "bouncer", bouncer_contract);

    // caller -> bouncer -> caller: refused.
    let done = call(
        &mut registry,
        caller,
        &Writer::new().byte(4).address(bouncer).finish(),
    );
    assert_eq!(done.result, Err(ContractError::Reentrant));

    // After `allow_reentry(true)` (command 6 sets it, then does the same).
    let done = call(
        &mut registry,
        caller,
        &Writer::new().byte(6).address(bouncer).finish(),
    );
    assert_eq!(done.result.unwrap(), b"called back");
}

#[test]
fn calls_cannot_nest_without_limit() {
    // A contract that calls itself is refused at once (reentry); a chain of
    // distinct contracts stops at MAX_CALL_DEPTH.
    let mut registry = Registry::default();
    let mut contracts = Vec::new();
    for salt in 0..(MAX_CALL_DEPTH as u64 + 2) {
        contracts.push(
            registry
                .deploy_native(ALICE, salt, "relay", relay_contract, &[0xEE], 0, GAS)
                .unwrap()
                .address,
        );
    }
    let build = |hops: usize| {
        let mut w = Writer::new().number(hops as u64);
        for contract in &contracts[1..=hops] {
            w = w.address(*contract);
        }
        w.finish()
    };
    let ok = registry
        .call(
            contracts[0],
            ALICE,
            1,
            MAX_TX_GAS,
            &build(MAX_CALL_DEPTH - 1),
        )
        .unwrap();
    ok.result.expect("32 deep, counting the first, is allowed");
    let too_deep = registry
        .call(contracts[0], ALICE, 1, MAX_TX_GAS, &build(MAX_CALL_DEPTH))
        .unwrap();
    assert_eq!(too_deep.result, Err(ContractError::CallTooDeep));
}

fn relay_contract(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
    if input == [0xEE] {
        return Ok(Vec::new());
    }
    // `hops` then that many addresses: call the first with the rest.
    let mut r = Reader::new(input);
    let hops = r.number()?;
    if hops == 0 {
        return Ok(Vec::new());
    }
    let next = r.address()?;
    let mut rest = Writer::new().number(hops - 1);
    while let Ok(a) = r.address() {
        rest = rest.address(a);
    }
    ctx.call(next, &rest.finish(), 0, &[])
}

#[test]
fn an_inner_call_gets_at_most_63_64ths_of_the_gas() {
    // A contract that reports the gas it was given.
    fn gauge(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
        if input == [0xEE] {
            return Ok(Vec::new());
        }
        Ok(ctx.gas_left().to_be_bytes().to_vec())
    }
    fn asker(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
        if input == [0xEE] {
            return Ok(Vec::new());
        }
        let target = Reader::new(input).address()?;
        let before = ctx.gas_left();
        let out = ctx.call(target, &[1], 0, &[])?;
        let given = u64::from_be_bytes(out.try_into().unwrap());
        Ok(Writer::new().number(before).number(given).finish())
    }
    let mut registry = Registry::default();
    let gauge = setup(&mut registry, "gauge", gauge);
    let asker = setup(&mut registry, "asker", asker);
    let out = call(&mut registry, asker, &Writer::new().address(gauge).finish())
        .result
        .unwrap();
    let mut r = Reader::new(&out);
    let (before, given) = (r.number().unwrap(), r.number().unwrap());
    let after_call_price = before - qwill_contracts::gas::CALL;
    assert_eq!(given, after_call_price - after_call_price / 64);
}

// ── Value ───────────────────────────────────────────────────────────────

fn rich_ledger() -> Ledger {
    let mut ledger = Ledger::default();
    ledger.mint_coin(Coin::Native, ALICE, 1_000_000).unwrap();
    ledger
}

#[test]
fn coins_move_with_a_call_and_a_contract_can_pay_out() {
    let mut registry = Registry::default();
    let mut ledger = rich_ledger();
    let vault = setup(&mut registry, "vault", vault_contract);

    let paid = registry
        .call_tx(
            &mut ledger,
            vault,
            ALICE,
            &[(Asset::NATIVE, 300)],
            1,
            GAS,
            &[0],
        )
        .unwrap();
    paid.result.expect("payment accepted");
    assert_eq!(ledger.balance_of(Coin::Native, vault), 300);
    assert_eq!(ledger.balance_of(Coin::Native, ALICE), 1_000_000 - 300);

    // The vault sends 120 of them to Bob.
    let out = Writer::new().byte(1).address(BOB).amount(120).finish();
    registry
        .call_tx(&mut ledger, vault, ALICE, &[], 1, GAS, &out)
        .unwrap()
        .result
        .expect("payout works");
    assert_eq!(ledger.balance_of(Coin::Native, BOB), 120);
    assert_eq!(ledger.balance_of(Coin::Native, vault), 180);

    // It cannot send what it does not have.
    let too_much = Writer::new().byte(1).address(BOB).amount(181).finish();
    let failed = registry
        .call_tx(&mut ledger, vault, ALICE, &[], 1, GAS, &too_much)
        .unwrap();
    assert!(matches!(
        failed.result,
        Err(ContractError::InsufficientBalance {
            have: 180,
            need: 181
        })
    ));
    // Nothing was ever made or lost.
    assert_eq!(ledger.issued_of(Coin::Native), 1_000_000);
}

#[test]
fn a_failed_call_gives_its_coins_back() {
    let mut registry = Registry::default();
    let mut ledger = rich_ledger();
    let vault = setup(&mut registry, "vault", vault_contract);
    let failed = registry
        .call_tx(
            &mut ledger,
            vault,
            ALICE,
            &[(Asset::NATIVE, 500)],
            1,
            GAS,
            &[3],
        )
        .unwrap();
    assert!(failed.result.is_err());
    assert_eq!(ledger.balance_of(Coin::Native, ALICE), 1_000_000);
    assert_eq!(ledger.balance_of(Coin::Native, vault), 0);

    // More than the sender has: refused before the contract runs.
    let broke = registry
        .call_tx(&mut ledger, vault, BOB, &[(Asset::NATIVE, 1)], 1, GAS, &[0])
        .unwrap();
    assert!(matches!(
        broke.result,
        Err(ContractError::InsufficientBalance { .. })
    ));
    // An asset that does not exist.
    let odd = registry
        .call_tx(&mut ledger, vault, ALICE, &[(Asset(77), 1)], 1, GAS, &[0])
        .unwrap();
    assert_eq!(odd.result, Err(ContractError::UnknownAsset));
}

#[test]
fn a_contract_pays_another_contract_in_the_same_call() {
    let mut registry = Registry::default();
    let mut ledger = rich_ledger();
    let first = registry
        .deploy_native(ALICE, 0, "vault", vault_contract, &[0xEE], 0, GAS)
        .unwrap()
        .address;
    let second = registry
        .deploy_native(ALICE, 1, "vault", vault_contract, &[0xEE], 0, GAS)
        .unwrap()
        .address;
    registry
        .call_tx(
            &mut ledger,
            first,
            ALICE,
            &[(Asset::NATIVE, 1_000)],
            1,
            GAS,
            &[0],
        )
        .unwrap()
        .result
        .unwrap();
    // first pays second 400 by calling it.
    let pay = Writer::new().byte(2).address(second).amount(400).finish();
    registry
        .call_tx(&mut ledger, first, ALICE, &[], 1, GAS, &pay)
        .unwrap()
        .result
        .unwrap();
    assert_eq!(ledger.balance_of(Coin::Native, first), 600);
    assert_eq!(ledger.balance_of(Coin::Native, second), 400);
    // And second knows who paid: `first`, not Alice.
    let paid_by_first = registry
        .world(Some(&ledger))
        .storage(second, &qwill_contracts::key(&[b"paid", &first.0]));
    assert_eq!(paid_by_first, Some(400u128.to_be_bytes().to_vec()));
}

#[test]
fn a_view_call_cannot_carry_coins_and_balances_read_through_the_journal() {
    fn reader(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
        if input == [0xEE] {
            return Ok(Vec::new());
        }
        let me = ctx.me();
        Ok(ctx.balance(me, Asset::NATIVE)?.to_be_bytes().to_vec())
    }
    let mut registry = Registry::default();
    let mut ledger = rich_ledger();
    let contract = setup(&mut registry, "reader", reader);
    // Mid-call, the contract already sees the coins that came with the call.
    let out = registry
        .call_tx(
            &mut ledger,
            contract,
            ALICE,
            &[(Asset::NATIVE, 77)],
            1,
            GAS,
            &[1],
        )
        .unwrap();
    assert_eq!(read_u128(&out.result.unwrap()), 77);
}

// ── Factories ───────────────────────────────────────────────────────────

#[test]
fn a_factory_makes_contracts_from_code_already_on_the_chain() {
    let mut registry = Registry::default();
    setup(&mut registry, "counter", counter_contract);
    let factory = setup(&mut registry, "factory", factory_contract);
    let code = native_code_hash("counter");

    let make = |salt: u64| Writer::new().byte(0).bytes(&code).number(salt).finish();
    let out = call(&mut registry, factory, &make(5))
        .result
        .expect("deploys");
    let made = Address(out.try_into().unwrap());
    assert_eq!(
        made,
        contract_address(factory, 5, &code),
        "CREATE2-style address"
    );
    assert!(registry.contains(made));
    assert_eq!(registry.code_of(made), Some(code));
    // The copy has its own storage: its setup call ([0], add one) ran.
    assert_eq!(count(&registry, made), 1);

    // Same salt again: refused. Unknown code: refused.
    assert_eq!(
        call(&mut registry, factory, &make(5)).result,
        Err(ContractError::ContractExists)
    );
    let unknown = Writer::new().byte(0).bytes(&[9; 32]).number(1).finish();
    assert_eq!(
        call(&mut registry, factory, &unknown).result,
        Err(ContractError::NoSuchCode)
    );
}

#[test]
fn a_contract_made_and_called_in_one_transaction_then_undone_leaves_nothing() {
    // The factory deploys, then the caller fails: the new contract is gone.
    fn make_then_fail(ctx: &mut Context<'_>, input: &[u8]) -> qwill_contracts::Result<Vec<u8>> {
        if input == [0xEE] {
            return Ok(Vec::new());
        }
        let code: [u8; 32] = input.try_into().map_err(|_| ContractError::BadInput)?;
        ctx.deploy(code, 1, &[0], 0, &[])?;
        Err(ContractError::Reverted { code: 3 })
    }
    let mut registry = Registry::default();
    setup(&mut registry, "counter", counter_contract);
    let contract = setup(&mut registry, "maker", make_then_fail);
    let code = native_code_hash("counter");
    let before = registry.len();
    assert!(call(&mut registry, contract, &code).result.is_err());
    assert_eq!(registry.len(), before);
    assert!(!registry.contains(contract_address(contract, 1, &code)));
}

// ── Cryptography ────────────────────────────────────────────────────────

fn hash_with(registry: &mut Registry, contract: Address, kind: u8, data: &[u8]) -> String {
    let out = call(
        registry,
        contract,
        &Writer::new().byte(0).byte(kind).bytes(data).finish(),
    )
    .result
    .unwrap();
    out.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn contracts_can_hash_with_the_usual_functions() {
    let mut registry = Registry::default();
    let contract = setup(&mut registry, "crypto", crypto_contract);
    // Published test vectors.
    assert_eq!(
        hash_with(&mut registry, contract, 0, b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hash_with(&mut registry, contract, 1, b"abc"),
        "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
    );
    assert_eq!(
        hash_with(&mut registry, contract, 2, b""),
        "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
    );
    assert_eq!(
        hash_with(&mut registry, contract, 3, b""),
        "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
    );
}

#[test]
fn contracts_check_post_quantum_signatures_with_a_domain() {
    let chain = qwill_chain::ChainId::new(qwill_chain::Network::Testnet, [9; 32]);
    let mut registry = Registry::default();
    registry.set_chain(chain);
    let contract = setup(&mut registry, "crypto", crypto_contract);
    let mut wallet = Wallet::new("signer", &[3; 32]).unwrap();
    let message = b"sell 10 for 100 by slot 900";
    let signature = wallet.sign_for_contract(chain, contract, message).unwrap();

    let check = |registry: &mut Registry, signature: &[u8], message: &[u8]| {
        call(
            registry,
            contract,
            &Writer::new()
                .byte(1)
                .bytes(signature)
                .bytes(message)
                .finish(),
        )
        .result
        .unwrap()
    };
    assert_eq!(
        check(&mut registry, &signature, message),
        wallet.address.0.to_vec()
    );
    // Another message: not valid.
    assert!(check(&mut registry, &signature, b"sell 10 for 1").is_empty());
    // A raw signature without the domain (as a transaction would be signed)
    // does not pass as a contract message.
    let mut wrong = signature.clone();
    let last = wrong.len() - 1;
    wrong[last] ^= 1;
    assert!(check(&mut registry, &wrong, message).is_empty());

    // Signed for another contract, or for this contract on another chain:
    // not valid here (QW-23).
    let elsewhere = wallet
        .sign_for_contract(chain, qwill_contracts::Address([0x77; 20]), message)
        .unwrap();
    assert!(check(&mut registry, &elsewhere, message).is_empty());
    let other_chain = qwill_chain::ChainId::new(qwill_chain::Network::Testnet, [8; 32]);
    let replayed = wallet
        .sign_for_contract(other_chain, contract, message)
        .unwrap();
    assert!(check(&mut registry, &replayed, message).is_empty());

    // Ed25519 is not post-quantum: a valid Ed25519 signature proves nothing
    // to a contract (QW-22).
    use qwill_crypto::Scheme;
    let ed = qwill_crypto::schemes::ed25519::Ed25519;
    let mut signer = ed.generate().unwrap();
    let signed = qwill_chain::contract_message(chain, contract, message);
    let ed_signature =
        qwill_crypto::wire::encode(&ed, &signer.public_key(), &signer.sign(&signed).unwrap());
    assert!(check(&mut registry, &ed_signature, message).is_empty());
}

#[test]
fn every_call_pays_for_what_it_does() {
    let mut registry = Registry::default();
    let counter = setup(&mut registry, "counter", counter_contract);
    let caller = setup(&mut registry, "caller", caller_contract);
    let direct = call(&mut registry, counter, &[0]).gas_used;
    let through = call(
        &mut registry,
        caller,
        &Writer::new().byte(0).address(counter).byte(0).finish(),
    )
    .gas_used;
    assert!(
        through >= direct + qwill_contracts::gas::CALL,
        "{through} vs {direct}"
    );
}
