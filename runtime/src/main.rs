//! The Qwill runtime: fees, transfers, nonces and block rewards, as a
//! program the chain stores and can replace by an on-chain vote.
//!
//! The node runs this on `qwill-rv` for every transaction (`APPLY`), every
//! admission check (`CHECK`) and every final block (`END_BLOCK`), and answers
//! its `ecall`s (see `qwill-runtime-api`). Everything it does to accounts goes
//! through those calls, and the node checks that the coins it creates equal
//! the rise in total issuance: a runtime can change the rules, never make
//! coins out of nowhere.
//!
//! Dev notes:
//! - No OS, no std. A bump allocator over a static arena; a fresh machine per
//!   call, so nothing leaks from one call to the next.
//! - A panic is `ebreak`: the node rolls back what this call changed (up to
//!   the last contract call it made) and treats the call as failed.
//! - The numbers below are the genesis rules. They match the node's
//!   `settings.rs`, and a test holds the two together.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use qwill_runtime_api::{
    kind, method, nr, outcome, status, Applied, Apply, CallArgs, Check, DeployArgs, EndBlock,
    Params, ParamsAt, Payout, Payouts, Price, Reader, Verdict, Version, Writer, FEE_POOL,
    SPEC_NAME,
};

// ── The rules ───────────────────────────────────────────────────────────

#[cfg(not(any(
    feature = "upgrade-test",
    feature = "upgrade-test-broken",
    feature = "upgrade-test-v3",
    feature = "upgrade-test-hog"
)))]
const SPEC_VERSION: u32 = 1;
#[cfg(any(
    feature = "upgrade-test",
    feature = "upgrade-test-broken",
    feature = "upgrade-test-hog"
))]
const SPEC_VERSION: u32 = 2;
#[cfg(feature = "upgrade-test-v3")]
const SPEC_VERSION: u32 = 3;

#[cfg(not(feature = "upgrade-test"))]
const FEE_BASE: u128 = 1_000;
#[cfg(feature = "upgrade-test")]
const FEE_BASE: u128 = 2_000;

const FEE_PER_GAS: u128 = 10;
const FEE_PER_DEPLOY_BYTE: u128 = 10;
const MAX_TX_GAS: u64 = 5_000_000;

const POINTS_VOTE: u64 = 10;
const POINTS_PROPOSE: u64 = 20;
const POINTS_PER_TX: u64 = 2;

const COIN_UNIT: u128 = 1_000_000;
const SLOTS_PER_YEAR: u64 = 365 * 86_400 / 4;

/// (reward per seat per slot, slots between halvings) for each network id.
fn economics(network: u64) -> (u128, u64) {
    match network {
        2 => (6_000, 2 * SLOTS_PER_YEAR),
        _ => (COIN_UNIT, 0),
    }
}

fn reward_per_seat_at(network: u64, slot: u64) -> u128 {
    let (per_seat, halving) = economics(network);
    if halving == 0 {
        return per_seat;
    }
    let halvings = slot / halving;
    if halvings >= 128 {
        0
    } else {
        per_seat >> halvings
    }
}

// ── Host calls ──────────────────────────────────────────────────────────

mod sys {
    use super::nr;

    #[inline(always)]
    pub fn ecall(n: u64, a0: u64, a1: u64) -> (u64, u64) {
        let (r0, r1);
        // SAFETY: `ecall` hands control to the node, which reads or writes
        // only the memory named by the arguments, as the API documents.
        unsafe {
            core::arch::asm!(
                "ecall",
                inlateout("a0") a0 => r0,
                inlateout("a1") a1 => r1,
                in("a7") n,
                options(nostack),
            );
        }
        (r0, r1)
    }

    pub fn exit(code: u64) -> ! {
        ecall(nr::EXIT, code, 0);
        #[allow(clippy::empty_loop)]
        loop {}
    }

    fn ptr<T>(p: *const T) -> u64 {
        p as usize as u64
    }

    pub fn input() -> alloc::vec::Vec<u8> {
        let len = ecall(nr::INPUT_LEN, 0, 0).0 as usize;
        let mut buf = alloc::vec![0u8; len];
        ecall(nr::INPUT_READ, ptr(buf.as_mut_ptr()), len as u64);
        buf
    }

    pub fn output(bytes: &[u8]) {
        ecall(nr::OUTPUT_WRITE, ptr(bytes.as_ptr()), bytes.len() as u64);
    }

    pub fn balance(who: &[u8; 20]) -> u128 {
        let mut out = [0u8; 16];
        ecall(nr::BALANCE, ptr(who.as_ptr()), ptr(out.as_mut_ptr()));
        u128::from_le_bytes(out)
    }

    pub fn set_balance(who: &[u8; 20], amount: u128) {
        let bytes = amount.to_le_bytes();
        ecall(nr::SET_BALANCE, ptr(who.as_ptr()), ptr(bytes.as_ptr()));
    }

    pub fn nonce(who: &[u8; 20]) -> u64 {
        ecall(nr::NONCE, ptr(who.as_ptr()), 0).0
    }

    pub fn set_nonce(who: &[u8; 20], nonce: u64) {
        ecall(nr::SET_NONCE, ptr(who.as_ptr()), nonce);
    }

    pub fn issued() -> u128 {
        let mut out = [0u8; 16];
        ecall(nr::ISSUED, ptr(out.as_mut_ptr()), 0);
        u128::from_le_bytes(out)
    }

    pub fn set_issued(amount: u128) {
        let bytes = amount.to_le_bytes();
        ecall(nr::SET_ISSUED, ptr(bytes.as_ptr()), 0);
    }

    pub fn network() -> u64 {
        ecall(nr::NETWORK, 0, 0).0
    }

    /// `(0 or an error code, gas used)`.
    pub fn call(args: &super::CallArgs) -> (u64, u64) {
        let bytes = args.to_bytes();
        ecall(nr::CALL, ptr(bytes.as_ptr()), 0)
    }

    pub fn deploy(args: &super::DeployArgs) -> (u64, u64) {
        let bytes = args.to_bytes();
        ecall(nr::DEPLOY, ptr(bytes.as_ptr()), 0)
    }

    /// `(0 or 1, the slot the seat stops voting)`.
    pub fn leave() -> (u64, u64) {
        ecall(nr::LEAVE, 0, 0)
    }

    pub fn addr<T>(p: *const T) -> u64 {
        ptr(p)
    }
}

// ── Memory ──────────────────────────────────────────────────────────────

mod heap {
    use core::alloc::{GlobalAlloc, Layout};
    use core::cell::UnsafeCell;

    const ARENA: usize = 1536 * 1024;

    pub struct Bump {
        arena: UnsafeCell<[u8; ARENA]>,
        next: UnsafeCell<usize>,
    }

    // SAFETY: the runtime is single-threaded; there is exactly one hart.
    unsafe impl Sync for Bump {}

    impl Bump {
        pub const fn new() -> Self {
            Self {
                arena: UnsafeCell::new([0; ARENA]),
                next: UnsafeCell::new(0),
            }
        }
    }

    // SAFETY: hands out non-overlapping, aligned ranges of the arena and never
    // reuses them; null when the arena is spent.
    unsafe impl GlobalAlloc for Bump {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: single hart, so no other reference to `next` is live.
            let next = unsafe { &mut *self.next.get() };
            let base = self.arena.get() as *mut u8 as usize;
            let start = (base + *next).next_multiple_of(layout.align());
            let end = match start.checked_add(layout.size()) {
                Some(end) if end <= base + ARENA => end,
                _ => return core::ptr::null_mut(),
            };
            *next = end - base;
            start as *mut u8
        }
        unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
    }
}

#[global_allocator]
static HEAP: heap::Bump = heap::Bump::new();

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // SAFETY: `ebreak` stops the machine; the node sees a trap.
    unsafe { core::arch::asm!("ebreak", options(noreturn)) }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let input = sys::input();
    match run(&input) {
        Some(out) => {
            sys::output(&out);
            sys::exit(0)
        }
        None => sys::exit(2),
    }
}

// ── Transactions ────────────────────────────────────────────────────────

enum Body<'a> {
    Transfer {
        to: [u8; 20],
        amount: u128,
    },
    Call {
        contract: [u8; 20],
        gas: u64,
        value: Option<u128>,
        input: &'a [u8],
    },
    Leave,
    Deploy {
        salt: u64,
        gas: u64,
        code: &'a [u8],
        init: &'a [u8],
    },
}

fn parse(bytes: &[u8]) -> Option<Body<'_>> {
    let mut r = Reader::new(bytes);
    let body = match r.u8()? {
        kind::TRANSFER => {
            if r.u8()? != 0 {
                return None; // the native coin is the only coin
            }
            Body::Transfer {
                to: r.address()?,
                amount: r.u128()?,
            }
        }
        kind::CALL => Body::Call {
            contract: r.address()?,
            gas: r.u64()?,
            value: None,
            input: r.bytes()?,
        },
        kind::LEAVE => Body::Leave,
        kind::DEPLOY => Body::Deploy {
            salt: r.u64()?,
            gas: r.u64()?,
            code: r.bytes()?,
            init: r.bytes()?,
        },
        kind::CALL_WITH => {
            let contract = r.address()?;
            let gas = r.u64()?;
            if r.u8()? != 1 || r.u8()? != 0 {
                return None; // exactly one entry, the native coin
            }
            let value = r.u128()?;
            Body::Call {
                contract,
                gas,
                value: Some(value),
                input: r.bytes()?,
            }
        }
        // Runtime upgrades (kinds 5 and 6) are the node's business alone.
        _ => return None,
    };
    r.is_empty().then_some(body)
}

// ── Fees ────────────────────────────────────────────────────────────────
//
// A transaction is measured in gas units: `FEE_BASE / FEE_PER_GAS` for
// being a transaction, the gas its call or deploy used, and
// `FEE_PER_DEPLOY_BYTE / FEE_PER_GAS` per byte of code it leaves. It pays
// those units at `min(max_fee, base_fee + tip)` each. `FEE_PER_GAS` is the
// floor the base fee never goes below, so a transaction signed without
// prices (max fee = the floor, no tip) costs exactly what it always did
// while the chain is quiet.
//
// Where a fee goes: the floor part is shared by the slot's validators (as
// always); the base fee above the floor is burned, so a proposer gains
// nothing by filling blocks to push it up; the tip goes to the proposer.

/// Gas units a transaction pays for, having used `gas_used`.
fn units(body: &Body, gas_used: u64) -> u128 {
    let base = FEE_BASE / FEE_PER_GAS;
    match body {
        Body::Leave => 0,
        Body::Transfer { .. } => base,
        Body::Call { .. } => base + u128::from(gas_used),
        Body::Deploy { code, .. } => {
            base + u128::from(gas_used) + code.len() as u128 * FEE_PER_DEPLOY_BYTE / FEE_PER_GAS
        }
    }
}

/// The most gas units `body` can pay for.
fn units_cap(body: &Body) -> u128 {
    match body {
        Body::Call { gas, .. } | Body::Deploy { gas, .. } => units(body, (*gas).min(MAX_TX_GAS)),
        _ => units(body, 0),
    }
}

/// The most `body` can cost at `max_fee` per gas: what is reserved.
fn fee_cap(body: &Body, max_fee: u128) -> u128 {
    units_cap(body).saturating_mul(max_fee)
}

/// What each unit costs: the base fee plus as much of the tip as the
/// sender's maximum leaves room for.
fn unit_price(price: &Price) -> u128 {
    price.max_fee.min(price.base_fee.saturating_add(price.tip))
}

fn verdict(sender: &[u8; 20], body: &Body, price: &Price) -> Verdict {
    if price.max_fee < price.base_fee {
        return Verdict {
            status: status::FEE_TOO_LOW,
            a: price.base_fee,
            b: price.max_fee,
        };
    }
    let fee = fee_cap(body, price.max_fee);
    let have = sys::balance(sender);
    if have < fee {
        return Verdict {
            status: status::CANNOT_PAY_FEE,
            a: have,
            b: fee,
        };
    }
    if let Body::Call {
        value: Some(value), ..
    } = body
    {
        let need = value.saturating_add(fee);
        if have < need {
            return Verdict {
                status: status::INSUFFICIENT_FUNDS,
                a: have,
                b: need,
            };
        }
    }
    Verdict::default()
}

/// Takes coins out of existence (the burned part of a fee).
fn burn(from: &[u8; 20], amount: u128) {
    let have = sys::balance(from);
    sys::set_balance(from, have - amount);
    sys::set_issued(sys::issued() - amount);
}

/// Moves coins. Nothing changes if it fails: `Err((have, need))`.
fn transfer(from: &[u8; 20], to: &[u8; 20], amount: u128) -> Result<(), (u128, u128)> {
    let have = sys::balance(from);
    if have < amount {
        return Err((have, amount));
    }
    sys::set_balance(from, have - amount);
    // Read the target AFTER writing the source, so a transfer to oneself
    // ends where it started.
    let target = sys::balance(to);
    sys::set_balance(to, target + amount);
    Ok(())
}

fn mint(who: &[u8; 20], amount: u128) {
    let issued = sys::issued()
        .checked_add(amount)
        .expect("issuance overflow");
    let balance = sys::balance(who)
        .checked_add(amount)
        .expect("balance overflow");
    sys::set_issued(issued);
    sys::set_balance(who, balance);
}

/// The broken test build passes the node's smoke test (run at slot 1), then
/// fails every call once live, so the tests can prove that a broken runtime
/// can still be replaced.
#[cfg(feature = "upgrade-test-broken")]
fn broken_from(slot: u64) {
    if slot >= 2 {
        panic!("broken on purpose");
    }
}
#[cfg(not(feature = "upgrade-test-broken"))]
fn broken_from(_slot: u64) {}

/// The hostile test build: every APPLY first creates 100,000 accounts by
/// setting their nonces, which the node's write limit must stop (QW-15).
#[cfg(feature = "upgrade-test-hog")]
fn hog() {
    for i in 0u64..100_000 {
        let mut who = [0x77; 20];
        who[..8].copy_from_slice(&i.to_le_bytes());
        sys::set_nonce(&who, 1);
    }
}
#[cfg(not(feature = "upgrade-test-hog"))]
fn hog() {}

fn apply(tx: Apply) -> Applied {
    hog();
    broken_from(tx.slot);
    let rejected = |status, a, b| Applied {
        outcome: outcome::REJECTED,
        status,
        a,
        b,
        ..Default::default()
    };
    let Some(body) = parse(tx.body) else {
        return rejected(status::UNKNOWN_KIND, 0, 0);
    };
    let expected = sys::nonce(&tx.sender);
    if tx.nonce != expected {
        return rejected(status::BAD_NONCE, expected.into(), tx.nonce.into());
    }
    let check = verdict(&tx.sender, &body, &tx.price);
    if check.status != status::OK {
        return rejected(check.status, check.a, check.b);
    }

    // Reserve the most it can cost, and use the number.
    let cap = fee_cap(&body, tx.price.max_fee);
    transfer(&tx.sender, &FEE_POOL, cap).expect("balance was just checked");
    sys::set_nonce(&tx.sender, expected + 1);

    let mut done = Applied {
        outcome: outcome::FAILED,
        ..Default::default()
    };
    match &body {
        Body::Transfer { to, amount } => match transfer(&tx.sender, to, *amount) {
            Ok(()) => done.outcome = outcome::MOVED,
            Err((have, need)) => {
                done.status = status::INSUFFICIENT_FUNDS;
                done.a = have;
                done.b = need;
            }
        },
        Body::Leave => {
            let (refused, leaves_at) = sys::leave();
            if refused == 0 {
                done.outcome = outcome::LEAVING;
                done.leaves_at = leaves_at;
            }
        }
        Body::Deploy {
            salt,
            gas,
            code,
            init,
        } => {
            let (failed, gas_used) = sys::deploy(&DeployArgs {
                salt: *salt,
                gas: (*gas).min(MAX_TX_GAS),
                code_ptr: sys::addr(code.as_ptr()),
                code_len: code.len() as u64,
                init_ptr: sys::addr(init.as_ptr()),
                init_len: init.len() as u64,
            });
            done.gas_used = gas_used;
            if failed == 0 {
                done.outcome = outcome::DEPLOYED;
            }
        }
        Body::Call {
            contract,
            gas,
            value,
            input,
        } => {
            let (failed, gas_used) = sys::call(&CallArgs {
                contract: *contract,
                value: value.unwrap_or(0),
                with_value: value.is_some(),
                gas: (*gas).min(MAX_TX_GAS),
                input_ptr: sys::addr(input.as_ptr()),
                input_len: input.len() as u64,
            });
            done.gas_used = gas_used;
            if failed == 0 {
                done.outcome = outcome::OK;
            }
        }
    }

    // What it really cost; the rest of the reservation goes back.
    let used = units(&body, done.gas_used).min(units_cap(&body));
    let price = unit_price(&tx.price);
    let fee = used * price;
    if cap > fee {
        transfer(&FEE_POOL, &tx.sender, cap - fee).expect("the pool holds the reservation");
    }
    // The floor stays in the pool for the validators; the base fee above it
    // is burned; the tip goes to the proposer.
    let burned = used * tx.price.base_fee.saturating_sub(FEE_PER_GAS);
    let tipped = used * (price - tx.price.base_fee);
    burn(&FEE_POOL, burned);
    transfer(&FEE_POOL, &tx.proposer, tipped).expect("the pool holds the fee");
    done.fee = fee;
    done.burned = burned;
    done.tipped = tipped;
    done
}

/// Splits `pool` among `points` in proportion; rounding dust goes to
/// `dust_to`. The shares add up to exactly `pool`.
fn split(pool: u128, points: &[([u8; 20], u64)], dust_to: &[u8; 20]) -> Vec<u128> {
    let total: u128 = points.iter().map(|(_, p)| u128::from(*p)).sum();
    if total == 0 {
        return Vec::new();
    }
    let mut shares: Vec<u128> = points
        .iter()
        .map(|(_, p)| {
            let p = u128::from(*p);
            pool / total * p + (pool % total) * p / total
        })
        .collect();
    let dust = pool - shares.iter().sum::<u128>();
    if let Some(i) = points.iter().position(|(who, _)| who == dust_to) {
        shares[i] += dust;
    }
    shares
}

fn end_block(block: EndBlock) -> Payouts {
    broken_from(block.slot);
    let mut points: BTreeMap<[u8; 20], u64> = BTreeMap::new();
    for voter in &block.voters {
        *points.entry(*voter).or_default() += POINTS_VOTE;
    }
    *points.entry(block.proposer).or_default() += POINTS_PROPOSE + POINTS_PER_TX * block.txs_served;
    let points: Vec<([u8; 20], u64)> = points.into_iter().collect();

    let network = sys::network();
    let pool = reward_per_seat_at(network, block.slot) * u128::from(block.seats);
    let fee_pool = sys::balance(&FEE_POOL);
    let shares = split(pool, &points, &block.proposer);
    let fee_shares = split(fee_pool, &points, &block.proposer);

    let mut paid = Vec::with_capacity(shares.len());
    for (((who, earned), amount), fees) in points.iter().zip(shares).zip(fee_shares) {
        mint(who, amount);
        transfer(&FEE_POOL, who, fees).expect("shares add up to the pool");
        paid.push(Payout {
            who: *who,
            points: *earned,
            amount,
            fees,
        });
    }
    Payouts(paid)
}

fn params(at: ParamsAt) -> Params {
    let network = sys::network();
    let per_seat = reward_per_seat_at(network, at.slot);
    Params {
        fee_base: FEE_BASE,
        fee_per_gas: FEE_PER_GAS,
        fee_per_deploy_byte: FEE_PER_DEPLOY_BYTE,
        reward_per_seat: per_seat,
        reward_pool: per_seat * u128::from(at.seats),
        halving_slots: economics(network).1,
    }
}

fn run(input: &[u8]) -> Option<Vec<u8>> {
    let mut r = Reader::new(input);
    Some(match r.u8()? {
        method::VERSION => Version {
            spec_version: SPEC_VERSION,
            name: SPEC_NAME.into(),
        }
        .encode(),
        method::CHECK => {
            let check = Check::decode(&mut r)?;
            match parse(check.body) {
                Some(body) => verdict(&check.sender, &body, &check.price).encode(),
                None => Verdict {
                    status: status::UNKNOWN_KIND,
                    a: 0,
                    b: 0,
                }
                .encode(),
            }
        }
        method::APPLY => apply(Apply::decode(&mut r)?).encode(),
        method::END_BLOCK => end_block(EndBlock::decode(&mut r)?).encode(),
        method::FEE_CAP => {
            let max_fee = r.u128()?;
            Writer::new()
                .u128(fee_cap(&parse(r.rest())?, max_fee))
                .finish()
        }
        method::PARAMS => params(ParamsAt::decode(&mut r)?).encode(),
        _ => return None,
    })
}
