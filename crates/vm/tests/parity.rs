//! Parity: the real `ManagedToken`, compiled to RISC-V and run through the VM,
//! must behave exactly like the native one.
//!
//! The same script of calls runs twice, once natively and once through the
//! VM, and after EVERY call these must match:
//!
//! - the result (the returned bytes, or the error code),
//! - the events,
//! - the whole state, byte for byte.
//!
//! Gas is the one thing that differs (the VM pays for its instructions too).
//!
//! Dev notes:
//! - The guest is `guests/managed-token`, built by
//!   `crates/vm/fixtures/build.sh` and committed as
//!   `tests/fixtures/managed_token.elf`, so these tests always run.
//! - To try an ELF you built yourself, set `QWILL_GUEST_ELF=/path/to/file`.
//! - To add a case, add a line to `SCRIPT`'s builder in `full_script`.

use qwill_contracts::{method, Address, Amount, Error, Outcome, State, Writer};
use qwill_vm::{Program, Vm};
use std::sync::OnceLock;

const GAS: u64 = 10_000_000;

// ── Getting the program ─────────────────────────────────────────────────

fn guest_elf() -> &'static [u8] {
    static ELF: OnceLock<Vec<u8>> = OnceLock::new();
    ELF.get_or_init(|| {
        let path = std::env::var("QWILL_GUEST_ELF").unwrap_or_else(|_| {
            format!(
                "{}/tests/fixtures/managed_token.elf",
                env!("CARGO_MANIFEST_DIR")
            )
        });
        std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    })
}

fn program() -> Option<Program> {
    Some(
        Vm::new()
            .load(guest_elf())
            .unwrap_or_else(|e| panic!("the VM refused the ManagedToken guest: {e}")),
    )
}

// ── The twin: one native state, one VM state ──────────────────────────

struct Twin {
    program: Program,
    native: State,
    elf: State,
    slot: u64,
    /// Gas used by each call, native then VM.
    gas: Vec<(u64, u64)>,
}

impl Twin {
    fn new(program: Program) -> Self {
        Self {
            program,
            native: State::default(),
            elf: State::default(),
            slot: 0,
            gas: Vec::new(),
        }
    }

    /// Runs one call both ways and insists they agree. Returns the outcome.
    fn call(&mut self, step: &str, caller: Address, input: &[u8]) -> Outcome<Vec<u8>> {
        self.slot += 1;
        let native = self.native.call(caller, self.slot, GAS, |ctx| {
            qwill_contracts::ManagedToken::dispatch(ctx, input)
        });
        let elf = self
            .program
            .call(&mut self.elf, caller, self.slot, GAS, input);

        assert_eq!(
            result_code(&native.result),
            result_code(&elf.result),
            "{step}: results differ\n  native: {:?}\n  elf:   {:?}",
            native.result,
            elf.result
        );
        assert_eq!(native.events, elf.events, "{step}: events differ");
        assert_eq!(self.native, self.elf, "{step}: state differs");
        assert!(
            elf.gas_used >= native.gas_used,
            "{step}: VM gas ({}) should include the native gas ({})",
            elf.gas_used,
            native.gas_used
        );
        self.gas.push((native.gas_used, elf.gas_used));
        elf
    }
}

/// A result reduced to what both worlds can agree on: the bytes, or the code.
/// (The VM side only carries the one-byte code, not the error's details.)
fn result_code(result: &Result<Vec<u8>, Error>) -> Result<Vec<u8>, u8> {
    result.clone().map_err(|e| match e {
        Error::Reverted { code } => code,
        other => other.code(),
    })
}

// ── Building call data ──────────────────────────────────────────────────

fn admin() -> Address {
    Address::from_byte(1)
}
fn bob() -> Address {
    Address::from_byte(2)
}
fn carol() -> Address {
    Address::from_byte(3)
}

fn call_data(method: u8) -> Writer {
    Writer::new().byte(method)
}
fn deploy(admin: Address, supply: Amount) -> Vec<u8> {
    call_data(method::DEPLOY)
        .address(admin)
        .amount(supply)
        .finish()
}
fn transfer(to: Address, amount: Amount) -> Vec<u8> {
    call_data(method::TRANSFER)
        .address(to)
        .amount(amount)
        .finish()
}
fn transfer_from(from: Address, to: Address, amount: Amount) -> Vec<u8> {
    call_data(method::TRANSFER_FROM)
        .address(from)
        .address(to)
        .amount(amount)
        .finish()
}
fn approve(spender: Address, amount: Amount) -> Vec<u8> {
    call_data(method::APPROVE)
        .address(spender)
        .amount(amount)
        .finish()
}
fn mint(to: Address, amount: Amount) -> Vec<u8> {
    call_data(method::MINT).address(to).amount(amount).finish()
}
fn burn(amount: Amount) -> Vec<u8> {
    call_data(method::BURN).amount(amount).finish()
}
fn bare(method: u8) -> Vec<u8> {
    call_data(method).finish()
}
fn balance_of(who: Address) -> Vec<u8> {
    call_data(method::BALANCE_OF).address(who).finish()
}
fn allowance(owner: Address, spender: Address) -> Vec<u8> {
    call_data(method::ALLOWANCE)
        .address(owner)
        .address(spender)
        .finish()
}

/// Every kind of call, succeeding and failing, in an order that makes each
/// one meaningful (you cannot burn before you have tokens).
fn full_script(twin: &mut Twin) {
    let zero = Address::ZERO;

    // Setup
    twin.call("deploy", admin(), &deploy(admin(), 1_000_000));
    twin.call("deploy twice", admin(), &deploy(admin(), 1));
    twin.call("deploy to zero", bob(), &deploy(zero, 1));

    // Moving tokens
    twin.call("transfer", admin(), &transfer(bob(), 250));
    twin.call("transfer on", bob(), &transfer(carol(), 100));
    twin.call("overdraw", bob(), &transfer(carol(), 1_000));
    twin.call("send to zero", bob(), &transfer(zero, 1));
    twin.call("send everything", carol(), &transfer(bob(), 100));
    twin.call("send from nothing", carol(), &transfer(bob(), 1));

    // Allowances
    twin.call("approve", bob(), &approve(carol(), 50));
    twin.call(
        "spend allowance",
        carol(),
        &transfer_from(bob(), carol(), 30),
    );
    twin.call(
        "overspend allowance",
        carol(),
        &transfer_from(bob(), carol(), 30),
    );
    twin.call(
        "spend with none",
        admin(),
        &transfer_from(bob(), admin(), 1),
    );

    // Roles
    twin.call("mint without role", bob(), &mint(bob(), 5));
    twin.call("mint", admin(), &mint(bob(), 5));
    twin.call("mint to overflow", admin(), &mint(bob(), Amount::MAX));
    twin.call("burn", admin(), &burn(100));
    twin.call("burn too much", bob(), &burn(1_000_000));

    // Pausing
    twin.call("pause without role", bob(), &bare(method::PAUSE));
    twin.call("pause", admin(), &bare(method::PAUSE));
    twin.call("pause again", admin(), &bare(method::PAUSE));
    twin.call("transfer while paused", bob(), &transfer(carol(), 1));
    twin.call("approve while paused", bob(), &approve(carol(), 7));
    twin.call("unpause", admin(), &bare(method::UNPAUSE));
    twin.call("unpause again", admin(), &bare(method::UNPAUSE));

    // Queries
    twin.call("total supply", bob(), &bare(method::TOTAL_SUPPLY));
    twin.call("balance admin", bob(), &balance_of(admin()));
    twin.call("balance bob", bob(), &balance_of(bob()));
    twin.call("balance carol", bob(), &balance_of(carol()));
    twin.call("allowance", bob(), &allowance(bob(), carol()));
    twin.call("paused?", bob(), &bare(method::PAUSED));
    twin.call("name (constant)", bob(), &bare(method::NAME));
    twin.call("symbol (constant)", bob(), &bare(method::SYMBOL));
    twin.call("decimals (constant)", bob(), &bare(method::DECIMALS));

    // Bad call data
    twin.call("empty", bob(), &[]);
    twin.call("unknown method", bob(), &[200]);
    twin.call("short arguments", bob(), &transfer(carol(), 1)[..10]);
    let mut long = transfer(carol(), 1);
    long.push(0);
    twin.call("trailing byte", bob(), &long);
}

// ── Tests ───────────────────────────────────────────────────────────────

#[test]
fn vm_and_native_agree_on_a_full_script() {
    let Some(program) = program() else { return };
    let mut twin = Twin::new(program);
    full_script(&mut twin);

    // The script really did something (guards against a test that compares
    // two empty states).
    assert!(twin.native.len() > 3, "script left almost no state");
}

fn deploy_with_metadata(name: &[u8], symbol: &[u8], decimals: u8) -> Vec<u8> {
    call_data(method::DEPLOY_WITH_METADATA)
        .address(admin())
        .amount(1_000)
        .bytes(name)
        .bytes(symbol)
        .byte(decimals)
        .finish()
}

#[test]
fn vm_and_native_agree_on_stored_metadata() {
    let Some(program) = program() else { return };
    let mut twin = Twin::new(program);
    twin.call(
        "bad symbol",
        admin(),
        &deploy_with_metadata(b"Moon", b"M-N", 6),
    );
    twin.call(
        "too many decimals",
        admin(),
        &deploy_with_metadata(b"Moon", b"MOON", 25),
    );
    let made = twin.call(
        "deploy",
        admin(),
        &deploy_with_metadata(b"Moon Coin", b"MOON", 6),
    );
    assert!(made.result.is_ok());
    twin.call(
        "deploy again",
        admin(),
        &deploy_with_metadata(b"Other", b"OTH", 0),
    );
    let name = twin.call("name", bob(), &bare(method::NAME));
    assert_eq!(
        name.result.unwrap(),
        Writer::new().bytes(b"Moon Coin").finish()
    );
    twin.call("symbol", bob(), &bare(method::SYMBOL));
    let decimals = twin.call("decimals", bob(), &bare(method::DECIMALS));
    assert_eq!(decimals.result.unwrap(), vec![6]);
    twin.call("transfer", admin(), &transfer(bob(), 10));
}

#[test]
fn the_vm_token_works_on_its_own_terms() {
    // Not a comparison: a plain end-to-end check through the VM only.
    let Some(program) = program() else { return };
    let mut state = State::default();
    let run = |state: &mut State, who, input: &[u8]| program.call(state, who, 1, GAS, input);

    run(&mut state, admin(), &deploy(admin(), 1_000))
        .result
        .unwrap();
    run(&mut state, admin(), &transfer(bob(), 400))
        .result
        .unwrap();

    let bytes = run(&mut state, bob(), &balance_of(bob())).result.unwrap();
    assert_eq!(Amount::from_be_bytes(bytes.try_into().unwrap()), 400);
    let bytes = run(&mut state, bob(), &balance_of(admin())).result.unwrap();
    assert_eq!(Amount::from_be_bytes(bytes.try_into().unwrap()), 600);

    // Failures come back as `Reverted` with the library's own code.
    let overdraw = run(&mut state, bob(), &transfer(carol(), 401));
    assert_eq!(
        overdraw.result,
        Err(Error::Reverted {
            code: Error::InsufficientBalance { have: 0, need: 0 }.code()
        })
    );
}

#[test]
fn vm_gas_is_deterministic() {
    let Some(program) = program() else { return };
    let gas_of = |program: &Program| {
        let mut twin = Twin::new(program.clone());
        full_script(&mut twin);
        twin.gas
    };
    assert_eq!(gas_of(&program), gas_of(&program));
}

#[test]
fn a_call_with_too_little_gas_fails_cleanly() {
    let Some(program) = program() else { return };
    let mut state = State::default();
    let outcome = program.call(&mut state, admin(), 1, 500, &deploy(admin(), 1_000));
    assert_eq!(outcome.result, Err(Error::OutOfGas));
    assert_eq!(outcome.gas_used, 500);
    assert!(state.is_empty());
}
