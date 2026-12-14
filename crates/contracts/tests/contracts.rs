//! Behaviour tests for the contract engine and the standard library.
//!
//! Dev notes: every test builds its own `State`, runs calls with the `run`
//! helper, and checks both the result and what is left in storage.

use qwill_contracts::{
    key, AccessControl, Address, Amount, Context, Error, Event, ManagedToken, Outcome, Ownable,
    Pausable, Result, Role, State, Token, DEFAULT_ADMIN, MINTER, PAUSER,
};

const GAS: u64 = 1_000_000;
const ALICE: Address = Address::from_byte(0xA1);
const BOB: Address = Address::from_byte(0xB0);
const CAROL: Address = Address::from_byte(0xCC);

/// Runs one call as `caller` with plenty of gas.
fn run<T>(
    state: &mut State,
    caller: Address,
    f: impl FnOnce(&mut Context<'_>) -> Result<T>,
) -> Outcome<T> {
    state.call(caller, 0, GAS, f)
}

/// Runs a call that must succeed, and returns its events.
fn ok<T>(outcome: Outcome<T>) -> Vec<Event> {
    outcome.result.expect("call should succeed");
    outcome.events
}

// ── Engine ──────────────────────────────────────────────────────────────
#[test]
fn keys_cannot_collide_across_part_boundaries() {
    assert_ne!(key(&[b"a", b"bc"]), key(&[b"ab", b"c"]));
    assert_ne!(key(&[b"abc"]), key(&[b"abc", b""]));
}

#[test]
fn a_failed_call_changes_nothing_and_emits_nothing() {
    let mut state = State::default();
    ok(run(&mut state, ALICE, |ctx| {
        ManagedToken::deploy(ctx, ALICE, 100)
    }));
    let before = state.clone();

    // Writes the sender's balance, then fails on the zero address.
    let outcome = run(&mut state, ALICE, |ctx| {
        Token::transfer_unchecked(ctx, ALICE, BOB, 40)?;
        Token::transfer_unchecked(ctx, ALICE, Address::ZERO, 10)
    });

    assert_eq!(outcome.result, Err(Error::ZeroAddress));
    assert!(outcome.events.is_empty(), "failed calls emit nothing");
    assert_eq!(state, before, "the first transfer must be rolled back");
    assert!(outcome.gas_used > 0, "failed calls still pay for the work");
}

#[test]
fn running_out_of_gas_rolls_back_and_uses_all_the_gas() {
    let mut state = State::default();
    let outcome = state.call(ALICE, 0, 150, |ctx| {
        ctx.set_u128(&[b"x"], 1)?; // costs about 100 + 2 * 3
        ctx.set_u128(&[b"y"], 1) // cannot afford this one
    });

    assert_eq!(outcome.result, Err(Error::OutOfGas));
    assert_eq!(outcome.gas_used, 150);
    assert!(state.is_empty());
}

#[test]
fn views_read_but_cannot_write() {
    let mut state = State::default();
    ok(run(&mut state, ALICE, |ctx| ctx.set_u128(&[b"n"], 7)));
    // (Writing inside `view` does not compile: it only receives `&Context`.)
    assert_eq!(state.view(|ctx| ctx.get_u128(&[b"n"])), Ok(7));
}

#[test]
fn the_same_calls_always_give_the_same_state() {
    let script = |state: &mut State| {
        ok(run(state, ALICE, |ctx| {
            ManagedToken::deploy(ctx, ALICE, 1_000)
        }));
        ok(run(state, ALICE, |ctx| {
            ManagedToken::transfer(ctx, BOB, 300)
        }));
        ok(run(state, BOB, |ctx| ManagedToken::approve(ctx, CAROL, 50)));
        ok(run(state, CAROL, |ctx| {
            ManagedToken::transfer_from(ctx, BOB, CAROL, 50)
        }));
    };
    let (mut a, mut b) = (State::default(), State::default());
    script(&mut a);
    script(&mut b);
    assert_eq!(a, b);
}

#[test]
fn zero_values_are_never_stored() {
    let mut state = State::default();
    ok(run(&mut state, ALICE, |ctx| {
        ManagedToken::deploy(ctx, ALICE, 100)
    }));
    let with_balance = state.len();

    // Alice sends everything to Bob: her balance key must disappear.
    ok(run(&mut state, ALICE, |ctx| Token::transfer(ctx, BOB, 100)));
    assert_eq!(
        state.len(),
        with_balance,
        "one balance key swapped for another"
    );

    // And burning it all removes the supply key too.
    ok(run(&mut state, BOB, |ctx| Token::burn(ctx, 100)));
    assert_eq!(
        state.len(),
        with_balance - 2,
        "balance and supply both gone"
    );
}

// ── Ownable ─────────────────────────────────────────────────────────────
fn owned_by_alice() -> State {
    let mut state = State::default();
    let events = ok(run(&mut state, ALICE, |ctx| Ownable::init(ctx, ALICE)));
    assert_eq!(
        events,
        [Event::OwnershipTransferred {
            previous: Address::ZERO,
            new: ALICE
        }]
    );
    state
}

#[test]
fn only_the_owner_passes_the_guard() {
    let state = owned_by_alice();
    assert_eq!(state.view(Ownable::owner), Ok(ALICE));
    assert!(state
        .clone()
        .call(ALICE, 0, GAS, |c| Ownable::only_owner(c))
        .result
        .is_ok());

    let denied = state.clone().call(BOB, 0, GAS, |c| Ownable::only_owner(c));
    assert_eq!(denied.result, Err(Error::NotOwner { caller: BOB }));
}

#[test]
fn ownership_can_be_handed_over_by_the_owner_only() {
    let mut state = owned_by_alice();

    let stolen = run(&mut state, BOB, |ctx| Ownable::transfer_ownership(ctx, BOB));
    assert_eq!(stolen.result, Err(Error::NotOwner { caller: BOB }));

    let events = ok(run(&mut state, ALICE, |ctx| {
        Ownable::transfer_ownership(ctx, BOB)
    }));
    assert_eq!(
        events,
        [Event::OwnershipTransferred {
            previous: ALICE,
            new: BOB
        }]
    );
    assert_eq!(state.view(Ownable::owner), Ok(BOB));

    // Alice lost her rights.
    assert!(run(&mut state, ALICE, |c| Ownable::only_owner(c))
        .result
        .is_err());
}

#[test]
fn ownership_cannot_go_to_the_zero_address() {
    let mut state = owned_by_alice();
    let outcome = run(&mut state, ALICE, |ctx| {
        Ownable::transfer_ownership(ctx, Address::ZERO)
    });
    assert_eq!(outcome.result, Err(Error::ZeroAddress));
    assert_eq!(state.view(Ownable::owner), Ok(ALICE));
}

#[test]
fn renouncing_leaves_no_owner_and_init_cannot_be_rerun() {
    let mut state = owned_by_alice();
    ok(run(&mut state, ALICE, |ctx| {
        Ownable::renounce_ownership(ctx)
    }));
    assert_eq!(state.view(Ownable::owner), Ok(Address::ZERO));

    // Nobody passes the guard, including the old owner.
    for who in [ALICE, BOB, Address::ZERO] {
        assert!(run(&mut state, who, |c| Ownable::only_owner(c))
            .result
            .is_err());
    }
    // The takeover this prevents: re-running init after a renounce.
    let retake = run(&mut state, BOB, |ctx| Ownable::init(ctx, BOB));
    assert_eq!(retake.result, Err(Error::AlreadyInitialized));
}

// ── AccessControl ───────────────────────────────────────────────────────
const AUDITOR: Role = Role::new("AUDITOR");

fn admin_is_alice() -> State {
    let mut state = State::default();
    ok(run(&mut state, ALICE, |ctx| {
        AccessControl::grant_role_unchecked(ctx, DEFAULT_ADMIN, ALICE)
    }));
    state
}

#[test]
fn admins_grant_and_revoke_roles() {
    let mut state = admin_is_alice();

    let events = ok(run(&mut state, ALICE, |ctx| {
        AccessControl::grant_role(ctx, AUDITOR, BOB)
    }));
    assert_eq!(
        events,
        [Event::RoleGranted {
            role: AUDITOR,
            account: BOB,
            sender: ALICE
        }]
    );
    assert_eq!(
        state.view(|c| AccessControl::has_role(c, AUDITOR, BOB)),
        Ok(true)
    );
    assert!(
        run(&mut state, BOB, |c| AccessControl::check_role(c, AUDITOR))
            .result
            .is_ok()
    );

    ok(run(&mut state, ALICE, |ctx| {
        AccessControl::revoke_role(ctx, AUDITOR, BOB)
    }));
    assert_eq!(
        state.view(|c| AccessControl::has_role(c, AUDITOR, BOB)),
        Ok(false)
    );
}

#[test]
fn only_admins_can_grant_or_revoke() {
    let mut state = admin_is_alice();
    let expected = Err(Error::MissingRole {
        account: BOB,
        role: DEFAULT_ADMIN,
    });

    let grant = run(&mut state, BOB, |ctx| {
        AccessControl::grant_role(ctx, AUDITOR, BOB)
    });
    assert_eq!(grant.result, expected);
    let revoke = run(&mut state, BOB, |ctx| {
        AccessControl::revoke_role(ctx, DEFAULT_ADMIN, ALICE)
    });
    assert_eq!(revoke.result, expected);
}

#[test]
fn repeating_a_grant_or_revoke_is_silent() {
    let mut state = admin_is_alice();
    let grant = |ctx: &mut Context| AccessControl::grant_role(ctx, AUDITOR, BOB);
    assert_eq!(ok(run(&mut state, ALICE, grant)).len(), 1);
    assert!(ok(run(&mut state, ALICE, grant)).is_empty());

    let revoke = |ctx: &mut Context| AccessControl::revoke_role(ctx, AUDITOR, BOB);
    assert_eq!(ok(run(&mut state, ALICE, revoke)).len(), 1);
    assert!(ok(run(&mut state, ALICE, revoke)).is_empty());
}

#[test]
fn you_can_only_renounce_your_own_roles() {
    let mut state = admin_is_alice();
    ok(run(&mut state, ALICE, |ctx| {
        AccessControl::grant_role(ctx, AUDITOR, BOB)
    }));

    let wrong = run(&mut state, ALICE, |ctx| {
        AccessControl::renounce_role(ctx, AUDITOR, BOB)
    });
    assert_eq!(wrong.result, Err(Error::CanOnlyRenounceForSelf));

    ok(run(&mut state, BOB, |ctx| {
        AccessControl::renounce_role(ctx, AUDITOR, BOB)
    }));
    assert_eq!(
        state.view(|c| AccessControl::has_role(c, AUDITOR, BOB)),
        Ok(false)
    );
}

// ── Pausable ────────────────────────────────────────────────────────────
#[test]
fn pausing_flips_the_switch_and_rejects_repeats() {
    let mut state = State::default();
    assert_eq!(state.view(Pausable::paused), Ok(false));

    let events = ok(run(&mut state, ALICE, Pausable::pause_unchecked));
    assert_eq!(events, [Event::Paused { account: ALICE }]);
    assert_eq!(state.view(Pausable::paused), Ok(true));
    assert_eq!(state.view(Pausable::when_not_paused), Err(Error::Paused));

    let again = run(&mut state, ALICE, Pausable::pause_unchecked);
    assert_eq!(again.result, Err(Error::Paused));

    let events = ok(run(&mut state, BOB, Pausable::unpause_unchecked));
    assert_eq!(events, [Event::Unpaused { account: BOB }]);
    let again = run(&mut state, BOB, Pausable::unpause_unchecked);
    assert_eq!(again.result, Err(Error::NotPaused));
}

// ── Token ───────────────────────────────────────────────────────────────
fn token_with_100_for_alice() -> State {
    let mut state = State::default();
    ok(run(&mut state, ALICE, |ctx| {
        Token::mint_unchecked(ctx, ALICE, 100)
    }));
    state
}

fn balance(state: &State, who: Address) -> Amount {
    state.view(|c| Token::balance_of(c, who)).expect("balance")
}

#[test]
fn minting_creates_supply_and_logs_a_transfer_from_nobody() {
    let mut state = State::default();
    let events = ok(run(&mut state, ALICE, |ctx| {
        Token::mint_unchecked(ctx, BOB, 70)
    }));
    assert_eq!(
        events,
        [Event::Transfer {
            from: Address::ZERO,
            to: BOB,
            amount: 70
        }]
    );
    assert_eq!(balance(&state, BOB), 70);
    assert_eq!(state.view(Token::total_supply), Ok(70));
}

#[test]
fn transfers_move_tokens_and_check_balances() {
    let mut state = token_with_100_for_alice();
    ok(run(&mut state, ALICE, |ctx| Token::transfer(ctx, BOB, 30)));
    assert_eq!((balance(&state, ALICE), balance(&state, BOB)), (70, 30));
    assert_eq!(
        state.view(Token::total_supply),
        Ok(100),
        "supply is unchanged"
    );

    let too_much = run(&mut state, BOB, |ctx| Token::transfer(ctx, ALICE, 31));
    assert_eq!(
        too_much.result,
        Err(Error::InsufficientBalance { have: 30, need: 31 })
    );
    assert_eq!(balance(&state, BOB), 30);
}

#[test]
fn sending_to_yourself_changes_nothing() {
    let mut state = token_with_100_for_alice();
    ok(run(&mut state, ALICE, |ctx| {
        Token::transfer(ctx, ALICE, 60)
    }));
    assert_eq!(balance(&state, ALICE), 100);
}

#[test]
fn the_zero_address_is_refused() {
    let mut state = token_with_100_for_alice();
    for outcome in [
        run(&mut state, ALICE, |c| Token::transfer(c, Address::ZERO, 1)),
        run(&mut state, ALICE, |c| Token::approve(c, Address::ZERO, 1)),
        run(&mut state, ALICE, |c| {
            Token::mint_unchecked(c, Address::ZERO, 1)
        }),
    ] {
        assert_eq!(outcome.result, Err(Error::ZeroAddress));
    }
}

#[test]
fn allowances_let_a_spender_move_tokens_once_approved() {
    let mut state = token_with_100_for_alice();

    let denied = run(&mut state, BOB, |ctx| {
        Token::transfer_from(ctx, ALICE, CAROL, 1)
    });
    assert_eq!(
        denied.result,
        Err(Error::InsufficientAllowance { have: 0, need: 1 })
    );

    let events = ok(run(&mut state, ALICE, |ctx| Token::approve(ctx, BOB, 40)));
    assert_eq!(
        events,
        [Event::Approval {
            owner: ALICE,
            spender: BOB,
            amount: 40
        }]
    );

    ok(run(&mut state, BOB, |ctx| {
        Token::transfer_from(ctx, ALICE, CAROL, 25)
    }));
    assert_eq!((balance(&state, ALICE), balance(&state, CAROL)), (75, 25));
    assert_eq!(state.view(|c| Token::allowance(c, ALICE, BOB)), Ok(15));

    let over = run(&mut state, BOB, |ctx| {
        Token::transfer_from(ctx, ALICE, CAROL, 16)
    });
    assert_eq!(
        over.result,
        Err(Error::InsufficientAllowance { have: 15, need: 16 })
    );
}

#[test]
fn an_unlimited_allowance_is_never_reduced() {
    let mut state = token_with_100_for_alice();
    ok(run(&mut state, ALICE, |ctx| {
        Token::approve(ctx, BOB, Amount::MAX)
    }));
    ok(run(&mut state, BOB, |ctx| {
        Token::transfer_from(ctx, ALICE, CAROL, 10)
    }));
    assert_eq!(
        state.view(|c| Token::allowance(c, ALICE, BOB)),
        Ok(Amount::MAX)
    );
}

#[test]
fn burning_lowers_balance_and_supply() {
    let mut state = token_with_100_for_alice();
    let events = ok(run(&mut state, ALICE, |ctx| Token::burn(ctx, 40)));
    assert_eq!(
        events,
        [Event::Transfer {
            from: ALICE,
            to: Address::ZERO,
            amount: 40
        }]
    );
    assert_eq!(balance(&state, ALICE), 60);
    assert_eq!(state.view(Token::total_supply), Ok(60));

    let too_much = run(&mut state, ALICE, |ctx| Token::burn(ctx, 61));
    assert_eq!(
        too_much.result,
        Err(Error::InsufficientBalance { have: 60, need: 61 })
    );
}

#[test]
fn supply_cannot_overflow() {
    let mut state = State::default();
    ok(run(&mut state, ALICE, |ctx| {
        Token::mint_unchecked(ctx, ALICE, Amount::MAX)
    }));
    let more = run(&mut state, ALICE, |ctx| Token::mint_unchecked(ctx, BOB, 1));
    assert_eq!(more.result, Err(Error::Overflow));
    assert_eq!(balance(&state, BOB), 0);
}

// ── ManagedToken: the pieces working together ───────────────────────────
fn managed() -> State {
    let mut state = State::default();
    ok(run(&mut state, ALICE, |ctx| {
        ManagedToken::deploy(ctx, ALICE, 1_000)
    }));
    state
}

#[test]
fn deploy_gives_the_admin_every_role_and_the_whole_supply() {
    let state = managed();
    for role in [DEFAULT_ADMIN, MINTER, PAUSER] {
        assert_eq!(
            state.view(|c| AccessControl::has_role(c, role, ALICE)),
            Ok(true)
        );
    }
    assert_eq!(balance(&state, ALICE), 1_000);
    assert_eq!(state.view(Token::total_supply), Ok(1_000));
}

#[test]
fn deploy_runs_only_once_and_needs_a_real_admin() {
    let mut state = managed();
    let again = run(&mut state, BOB, |ctx| ManagedToken::deploy(ctx, BOB, 1));
    assert_eq!(again.result, Err(Error::AlreadyInitialized));

    let mut fresh = State::default();
    let zero = run(&mut fresh, ALICE, |ctx| {
        ManagedToken::deploy(ctx, Address::ZERO, 0)
    });
    assert_eq!(zero.result, Err(Error::ZeroAddress));
}

#[test]
fn only_minters_mint() {
    let mut state = managed();

    let denied = run(&mut state, BOB, |ctx| ManagedToken::mint(ctx, BOB, 5));
    assert_eq!(
        denied.result,
        Err(Error::MissingRole {
            account: BOB,
            role: MINTER
        })
    );

    ok(run(&mut state, ALICE, |ctx| {
        AccessControl::grant_role(ctx, MINTER, BOB)
    }));
    ok(run(&mut state, BOB, |ctx| ManagedToken::mint(ctx, BOB, 5)));
    assert_eq!(balance(&state, BOB), 5);
}

#[test]
fn pausing_stops_moving_tokens_but_not_approvals() {
    let mut state = managed();

    let denied = run(&mut state, BOB, ManagedToken::pause);
    assert!(matches!(
        denied.result,
        Err(Error::MissingRole { role: PAUSER, .. })
    ));

    ok(run(&mut state, ALICE, ManagedToken::pause));
    for outcome in [
        run(&mut state, ALICE, |c| ManagedToken::transfer(c, BOB, 1)),
        run(&mut state, ALICE, |c| ManagedToken::burn(c, 1)),
        run(&mut state, ALICE, |c| ManagedToken::mint(c, BOB, 1)),
        run(&mut state, BOB, |c| {
            ManagedToken::transfer_from(c, ALICE, BOB, 1)
        }),
    ] {
        assert_eq!(outcome.result, Err(Error::Paused));
    }
    ok(run(&mut state, ALICE, |ctx| {
        ManagedToken::approve(ctx, BOB, 10)
    }));

    ok(run(&mut state, ALICE, ManagedToken::unpause));
    ok(run(&mut state, ALICE, |ctx| {
        ManagedToken::transfer(ctx, BOB, 1)
    }));
    assert_eq!(balance(&state, BOB), 1);
}
