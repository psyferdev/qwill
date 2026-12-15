//! Regression tests for the December 2026 security review (QW-09).

use qwill_contracts::{gas, Address, Error, Event, State, MAX_EVENTS_PER_TX};

fn caller() -> Address {
    Address::from_byte(0xA1)
}

#[test]
fn qw09_every_event_pays_for_its_bytes() {
    let state = State::default();
    let small = Event::Paused { account: caller() };
    let big = Event::Log {
        topics: vec![[7; 32]; 4],
        data: vec![9; 768],
    };
    let (small_len, big_len) = (small.encode().len() as u64, big.encode().len() as u64);
    // The same path a VM contract's EMIT takes: `Context::emit`.
    let one = state.dry_run(caller(), 0, 1_000_000, |ctx| ctx.emit(small.clone()));
    let two = state.dry_run(caller(), 0, 1_000_000, |ctx| ctx.emit(big.clone()));
    assert_eq!(one.gas_used, gas::EVENT + gas::WRITE_PER_BYTE * small_len);
    assert_eq!(two.gas_used, gas::EVENT + gas::WRITE_PER_BYTE * big_len);
    // `log` is charged once, not twice.
    let logged = state.dry_run(caller(), 0, 1_000_000, |ctx| {
        ctx.log(&[[7; 32]; 4], &[9; 768])
    });
    assert_eq!(logged.gas_used, two.gas_used);
}

#[test]
fn qw09_a_transaction_keeps_a_bounded_number_of_events() {
    let state = State::default();
    let outcome = state.dry_run(caller(), 0, u64::MAX / 2, |ctx| loop {
        ctx.emit(Event::Paused { account: caller() })?;
    });
    assert_eq!(outcome.result, Err::<(), _>(Error::TooManyEvents));
    let kept = state.dry_run(caller(), 0, u64::MAX / 2, |ctx| {
        for _ in 0..MAX_EVENTS_PER_TX {
            ctx.emit(Event::Paused { account: caller() })?;
        }
        Ok(())
    });
    assert_eq!(kept.events.len(), MAX_EVENTS_PER_TX);
}
