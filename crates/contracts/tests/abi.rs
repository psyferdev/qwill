//! Tests for the byte layer: events, error codes, call data, dry runs.
//!
//! Dev notes: these are the guarantees the VM relies on. If the VM and
//! the native engine ever disagree, the first thing to check is whether a
//! test here is missing.

use qwill_contracts::{
    method, Address, Amount, Error, Event, ManagedToken, Outcome, Result, Role, State, Token,
    Writer, DEFAULT_ADMIN, MAX_VALUE_LEN, MINTER,
};

const GAS: u64 = 1_000_000;
const ALICE: Address = Address::from_byte(0xA1);
const BOB: Address = Address::from_byte(0xB0);
const CAROL: Address = Address::from_byte(0xCC);

fn ok<T>(outcome: Outcome<T>) -> Vec<Event> {
    outcome.result.expect("call should succeed");
    outcome.events
}

// ── Events ──────────────────────────────────────────────────────────────
fn every_event() -> Vec<Event> {
    vec![
        Event::OwnershipTransferred {
            previous: ALICE,
            new: BOB,
        },
        Event::RoleGranted {
            role: MINTER,
            account: BOB,
            sender: ALICE,
        },
        Event::RoleRevoked {
            role: DEFAULT_ADMIN,
            account: BOB,
            sender: ALICE,
        },
        Event::Paused { account: ALICE },
        Event::Unpaused { account: BOB },
        Event::Transfer {
            from: Address::ZERO,
            to: BOB,
            amount: Amount::MAX,
        },
        Event::Approval {
            owner: ALICE,
            spender: CAROL,
            amount: 12_345,
        },
    ]
}

#[test]
fn every_event_survives_a_trip_through_bytes() {
    for event in every_event() {
        assert_eq!(
            Event::decode(&event.encode()),
            Ok(event.clone()),
            "{event:?}"
        );
    }
}

#[test]
fn damaged_events_are_rejected() {
    for event in every_event() {
        let bytes = event.encode();

        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(Event::decode(&longer), Err(Error::BadInput), "extra byte");

        for cut in 0..bytes.len() {
            assert!(Event::decode(&bytes[..cut]).is_err(), "cut at {cut}");
        }
    }
    assert_eq!(Event::decode(&[99]), Err(Error::BadInput), "unknown tag");
}

#[test]
fn event_sizes_match_the_documented_layout() {
    // tag + two addresses + 16-byte amount
    let transfer = Event::Transfer {
        from: ALICE,
        to: BOB,
        amount: 1,
    };
    assert_eq!(transfer.encode().len(), 1 + 20 + 20 + 16);
    // tag + (length byte + 6 name bytes) + two addresses
    let granted = Event::RoleGranted {
        role: MINTER,
        account: BOB,
        sender: ALICE,
    };
    assert_eq!(granted.encode().len(), 1 + (1 + 6) + 20 + 20);
}

// ── Roles ───────────────────────────────────────────────────────────────
#[test]
fn roles_compare_by_name_and_reject_long_names() {
    assert_eq!(
        Role::new("MINTER"),
        Role::from_bytes(b"MINTER").expect("fits")
    );
    assert_ne!(Role::new("MINTER"), Role::new("MINTER2"));
    assert_eq!(MINTER.to_string(), "MINTER");
    assert!(Role::from_bytes(&[b'x'; 33]).is_none());
    assert!(Role::from_bytes(&[b'x'; 32]).is_some());
}

// ── Error codes ─────────────────────────────────────────────────────────
#[test]
fn error_codes_are_unique_nonzero_and_named() {
    let errors = [
        Error::OutOfGas,
        Error::CorruptStorage,
        Error::AlreadyInitialized,
        Error::ZeroAddress,
        Error::Overflow,
        Error::NotOwner { caller: ALICE },
        Error::MissingRole {
            account: ALICE,
            role: MINTER,
        },
        Error::CanOnlyRenounceForSelf,
        Error::Paused,
        Error::NotPaused,
        Error::InsufficientBalance { have: 1, need: 2 },
        Error::InsufficientAllowance { have: 1, need: 2 },
        Error::BadInput,
        Error::ValueTooLarge,
        Error::Trap,
        Error::Reverted { code: 9 },
    ];
    let mut codes: Vec<u8> = errors.iter().map(Error::code).collect();
    codes.sort_unstable();
    assert_eq!(
        codes,
        (1..=16).collect::<Vec<u8>>(),
        "codes 1..=16, each once"
    );

    for error in &errors {
        assert_ne!(Error::code_name(error.code()), "unknown error");
    }
    assert_eq!(Error::code_name(200), "unknown error");
    assert_eq!(
        Error::Reverted { code: 9 }.to_string(),
        "reverted: paused (code 9)"
    );
}

// ── Limits ──────────────────────────────────────────────────────────────
#[test]
fn oversized_values_are_refused() {
    let mut state = State::default();
    let too_big = vec![0u8; MAX_VALUE_LEN + 1];
    let outcome = state.call(ALICE, 0, GAS, |ctx| ctx.set(&[b"k"], &too_big));
    assert_eq!(outcome.result, Err(Error::ValueTooLarge));

    let fits = vec![0u8; MAX_VALUE_LEN];
    ok(state.call(ALICE, 0, GAS, |ctx| ctx.set(&[b"k"], &fits)));
}

// ── Dry runs ────────────────────────────────────────────────────────────
#[test]
fn a_dry_run_reports_everything_but_changes_nothing() {
    let mut state = State::default();
    ok(state.call(ALICE, 0, GAS, |ctx| ManagedToken::deploy(ctx, ALICE, 100)));
    let before = state.clone();

    let outcome = state.dry_run(ALICE, 0, GAS, |ctx| Token::transfer(ctx, BOB, 40));
    assert!(outcome.result.is_ok());
    assert_eq!(outcome.events.len(), 1);
    assert!(outcome.gas_used > 0);
    assert_eq!(state, before, "dry runs never write");

    // The real call does the same thing, and does keep it.
    let real = state.call(ALICE, 0, GAS, |ctx| Token::transfer(ctx, BOB, 40));
    assert_eq!(real.events, outcome.events);
    assert_eq!(real.gas_used, outcome.gas_used);
    assert_ne!(state, before);
}

// ── Call data ───────────────────────────────────────────────────────────
fn data(method: u8) -> Writer {
    Writer::new().byte(method)
}

/// One scripted day in the life of a token, as (caller, call data) pairs.
fn script() -> Vec<(Address, Vec<u8>)> {
    vec![
        (
            ALICE,
            data(method::DEPLOY).address(ALICE).amount(1_000).finish(),
        ),
        (
            ALICE,
            data(method::TRANSFER).address(BOB).amount(300).finish(),
        ),
        (
            BOB,
            data(method::APPROVE).address(CAROL).amount(50).finish(),
        ),
        (
            CAROL,
            data(method::TRANSFER_FROM)
                .address(BOB)
                .address(CAROL)
                .amount(50)
                .finish(),
        ),
        (ALICE, data(method::MINT).address(CAROL).amount(7).finish()),
        (BOB, data(method::BURN).amount(25).finish()),
        (ALICE, data(method::PAUSE).finish()),
        (ALICE, data(method::UNPAUSE).finish()),
    ]
}

/// One call of the script, as a plain Rust function.
type DirectCall = Box<dyn Fn(&mut qwill_contracts::Context<'_>) -> Result<()>>;

/// The same script as plain Rust calls.
fn run_directly(state: &mut State) -> Vec<Vec<Event>> {
    let calls: Vec<DirectCall> = vec![
        Box::new(|c| ManagedToken::deploy(c, ALICE, 1_000)),
        Box::new(|c| ManagedToken::transfer(c, BOB, 300)),
        Box::new(|c| ManagedToken::approve(c, CAROL, 50)),
        Box::new(|c| ManagedToken::transfer_from(c, BOB, CAROL, 50)),
        Box::new(|c| ManagedToken::mint(c, CAROL, 7)),
        Box::new(|c| ManagedToken::burn(c, 25)),
        Box::new(ManagedToken::pause),
        Box::new(ManagedToken::unpause),
    ];
    script()
        .iter()
        .zip(calls)
        .map(|((caller, _), call)| ok(state.call(*caller, 0, GAS, call)))
        .collect()
}

#[test]
fn call_data_and_direct_calls_end_in_the_same_state_with_the_same_events() {
    let (mut direct, mut via_bytes) = (State::default(), State::default());
    let direct_events = run_directly(&mut direct);

    let byte_events: Vec<Vec<Event>> = script()
        .into_iter()
        .map(|(caller, input)| {
            ok(via_bytes.call(caller, 0, GAS, |ctx| ManagedToken::dispatch(ctx, &input)))
        })
        .collect();

    assert_eq!(via_bytes, direct, "same bytes in storage");
    assert_eq!(byte_events, direct_events, "same events, in the same order");
}

#[test]
fn views_through_call_data_return_big_endian_amounts() {
    let mut state = State::default();
    for (caller, input) in script() {
        ok(state.call(caller, 0, GAS, |ctx| ManagedToken::dispatch(ctx, &input)));
    }
    let ask = |input: Vec<u8>| -> Vec<u8> {
        state
            .dry_run(ALICE, 0, GAS, |ctx| ManagedToken::dispatch(ctx, &input))
            .result
            .expect("view")
    };

    let supply = ask(data(method::TOTAL_SUPPLY).finish());
    assert_eq!(
        Amount::from_be_bytes(supply.try_into().expect("16 bytes")),
        1_000 + 7 - 25
    );

    let bob = ask(data(method::BALANCE_OF).address(BOB).finish());
    assert_eq!(
        Amount::from_be_bytes(bob.try_into().expect("16 bytes")),
        300 - 50 - 25
    );

    let allowance = ask(data(method::ALLOWANCE).address(BOB).address(CAROL).finish());
    assert_eq!(
        Amount::from_be_bytes(allowance.try_into().expect("16 bytes")),
        0
    );

    assert_eq!(ask(data(method::PAUSED).finish()), [0]);
}

#[test]
fn badly_formed_call_data_is_refused_before_anything_runs() {
    let mut state = State::default();
    ok(state.call(ALICE, 0, GAS, |ctx| ManagedToken::deploy(ctx, ALICE, 100)));
    let before = state.clone();

    let bad: Vec<Vec<u8>> = vec![
        vec![],                                       // no method
        vec![200],                                    // unknown method
        data(method::TRANSFER).address(BOB).finish(), // amount missing
        data(method::TRANSFER)
            .address(BOB)
            .amount(1)
            .byte(0)
            .finish(), // extra byte
        data(method::PAUSE).byte(0).finish(),         // arguments to a no-argument call
    ];
    for input in bad {
        let outcome = state.call(ALICE, 0, GAS, |ctx| ManagedToken::dispatch(ctx, &input));
        assert_eq!(outcome.result, Err(Error::BadInput), "input {input:?}");
    }
    assert_eq!(state, before);
}

#[test]
fn errors_from_call_data_are_the_same_errors_as_direct_calls() {
    let mut state = State::default();
    ok(state.call(ALICE, 0, GAS, |ctx| ManagedToken::deploy(ctx, ALICE, 100)));

    let input = data(method::TRANSFER).address(CAROL).amount(5).finish();
    let outcome = state.call(BOB, 0, GAS, |ctx| ManagedToken::dispatch(ctx, &input));
    assert_eq!(
        outcome.result,
        Err(Error::InsufficientBalance { have: 0, need: 5 })
    );
}
