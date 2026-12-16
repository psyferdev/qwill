//! The host side of the `ecall` interface: what a contract can ask the VM to do.
//! Numbers and layouts are in `qwill_contracts::syscall`.
//!
//! Every ecall follows the same three steps (see `Host::ecall`):
//!   1. bill the instructions the contract ran since its last ecall,
//!   2. do the work (which bills its own gas, like native storage does),
//!   3. bring the machine's gas down to what the call has left.
//!
//! Dev notes:
//! - **One gas pool.** The contract's instructions and its storage operations
//!   are paid from the same `ctx.gas_left()`. The machine's gas is a mirror
//!   of it, resynced at every ecall.
//! - **A failed operation stops the contract.** The error is kept in
//!   `Host::fail` and `program.rs` ends the call with it. That is why the
//!   guest-side `Context` methods return `Ok` in practice.
//! - **Every length is checked before memory is touched.** A contract chooses
//!   the pointers and lengths it passes; nothing here trusts them. A bad
//!   pointer is a `Trap`, an oversize length is `ValueTooLarge` or `BadInput`.

use crate::settings::{
    MAX_EVENT_LEN, MAX_HASH_INPUT, MAX_INPUT_LEN, MAX_KEY_LEN, MAX_OUTPUT_LEN, MAX_SIGNATURE_LEN,
};
use qwill_contracts::syscall::{self as nr, DeployArgs};
use qwill_contracts::{
    Address, Asset, Context, Error, Event, HashKind, ADDRESS_LEN, MAX_VALUE_ITEMS, MAX_VALUE_LEN,
};
use qwill_rv::{Ctx, Flow};

/// What the ecalls can see: this call's `Context`, its input, and what the
/// contract has produced so far.
pub(crate) struct Host<'c, 's> {
    pub ctx: &'c mut Context<'s>,
    input: &'c [u8],
    pub output: Vec<u8>,
    /// What the last `CALL` returned (`RETURN_LEN` / `RETURN_READ`).
    returned: Vec<u8>,
    /// The code the contract passed to `EXIT`.
    pub exit_code: Option<u64>,
    /// Why the host stopped the contract, if it did.
    pub fail: Option<Error>,
}

impl<'c, 's> Host<'c, 's> {
    pub fn new(ctx: &'c mut Context<'s>, input: &'c [u8]) -> Self {
        Host {
            ctx,
            input,
            output: Vec::new(),
            returned: Vec::new(),
            exit_code: None,
            fail: None,
        }
    }
}

impl qwill_rv::Host for Host<'_, '_> {
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String> {
        let result = self.bill(cx).and_then(|()| self.dispatch(cx));
        match result {
            Ok(flow) => {
                // The work may have spent gas (storage, a nested call): the
                // machine may not run on gas the call no longer has.
                let behind = cx.gas_left().saturating_sub(self.ctx.gas_left());
                cx.charge(behind)?;
                Ok(flow)
            }
            Err(error) => {
                let message = error.to_string();
                self.fail = Some(error);
                Err(message)
            }
        }
    }
}

/// A bad pointer or length from the contract.
fn bad(_: String) -> Error {
    Error::Trap
}

impl Host<'_, '_> {
    /// Step 1: the instructions run since the last ecall.
    fn bill(&mut self, cx: &Ctx<'_>) -> Result<(), Error> {
        let used = self.ctx.gas_left().saturating_sub(cx.gas_left());
        self.ctx.consume_gas(used)
    }

    /// Step 2: the work itself.
    fn dispatch(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, Error> {
        let args: [u64; 7] = std::array::from_fn(|i| cx.arg(i));
        let a = |i: usize| args[i];
        match cx.call() {
            nr::EXIT => {
                self.exit_code = Some(a(0));
                return Ok(Flow::Halt);
            }
            nr::CALLER => write(cx, a(0), &self.ctx.caller().0)?,
            nr::SLOT => cx.set_ret(self.ctx.slot()),
            nr::INPUT_LEN => cx.set_ret(self.input.len() as u64),
            nr::INPUT_READ => write(cx, a(0), self.input)?,
            nr::OUTPUT_WRITE => {
                if a(1) > MAX_OUTPUT_LEN as u64 {
                    return Err(Error::ValueTooLarge);
                }
                self.output = read(cx, a(0), a(1))?;
            }
            nr::STORAGE_GET => {
                let key = read_key(cx, a(0), a(1))?;
                let answer = match self.ctx.get_raw(&key)? {
                    None => nr::MISSING,
                    Some(value) if value.len() as u64 > a(3) => nr::TOO_BIG,
                    Some(value) => {
                        write(cx, a(2), &value)?;
                        value.len() as u64
                    }
                };
                cx.set_ret(answer);
            }
            nr::STORAGE_SET => {
                if a(3) > MAX_VALUE_LEN as u64 {
                    return Err(Error::ValueTooLarge);
                }
                let key = read_key(cx, a(0), a(1))?;
                let value = read(cx, a(2), a(3))?;
                self.ctx.set_raw(key, &value)?;
            }
            nr::STORAGE_DELETE => {
                let key = read_key(cx, a(0), a(1))?;
                self.ctx.delete_raw(key)?;
            }
            nr::EMIT => {
                if a(1) > MAX_EVENT_LEN as u64 {
                    return Err(Error::BadInput);
                }
                // A contract cannot emit something the decoder would not accept.
                //
                // Any typed event may be emitted (an SDK token emits
                // `Transfer` like a native one), so an event means something
                // only together with its emitter, which every outcome
                // records. Nothing on the chain reads events; balances come
                // from state. Tools must check the emitter (QW-40).
                let event = Event::decode(&read(cx, a(0), a(1))?)?;
                self.ctx.emit(event)?;
            }

            // ── The world outside the contract ─────────────────────────────
            nr::ME => write(cx, a(0), &self.ctx.me().0)?,
            nr::ORIGIN => write(cx, a(0), &self.ctx.origin().0)?,
            nr::VALUE_COUNT => cx.set_ret(self.ctx.values().len() as u64),
            nr::VALUE_READ => {
                let mut bytes = Vec::new();
                for (asset, amount) in self.ctx.values() {
                    bytes.extend_from_slice(&asset.0.to_be_bytes());
                    bytes.extend_from_slice(&amount.to_be_bytes());
                }
                write(cx, a(0), &bytes)?;
            }
            nr::BALANCE => {
                let who = read_address(cx, a(0))?;
                let amount = self.ctx.balance(who, Asset(a(1)))?;
                write(cx, a(2), &amount.to_be_bytes())?;
            }
            nr::TRANSFER => {
                let to = read_address(cx, a(0))?;
                let amount = u128::from_be_bytes(read_array(cx, a(2))?);
                self.ctx.transfer(to, Asset(a(1)), amount)?;
            }
            nr::CALL => {
                if a(2) > MAX_INPUT_LEN as u64 {
                    return Err(Error::BadInput);
                }
                let contract = read_address(cx, a(0))?;
                let input = read(cx, a(1), a(2))?;
                let value = read_value(cx, a(4), a(5))?;
                let result = if a(6) != 0 {
                    self.ctx.view_call(contract, &input, a(3))
                } else {
                    self.ctx.call(contract, &input, a(3), &value)
                };
                let status = match result {
                    Ok(output) => {
                        self.returned = output;
                        0
                    }
                    Err(error) => {
                        self.returned = Vec::new();
                        u64::from(error.code())
                    }
                };
                cx.set_ret(status);
            }
            nr::RETURN_LEN => cx.set_ret(self.returned.len() as u64),
            nr::RETURN_READ => {
                // Each copy pays for its bytes: the callee's return value can
                // be 128 KiB, read again and again (QW-14).
                let words = (self.returned.len() as u64).div_ceil(32);
                self.ctx
                    .consume_gas(qwill_contracts::gas::COPY_PER_WORD * words)?;
                write(cx, a(0), &self.returned)?;
            }
            nr::DEPLOY => {
                let args = DeployArgs::from_bytes(&read_array(cx, a(0))?);
                if args.init_len > MAX_INPUT_LEN as u64 {
                    return Err(Error::BadInput);
                }
                let code: [u8; 32] = read_array(cx, args.code)?;
                let init = read(cx, args.init, args.init_len)?;
                let value = read_value(cx, args.value, args.value_count)?;
                let status = match self.ctx.deploy(code, args.salt, &init, args.gas, &value) {
                    Ok(address) => {
                        write(cx, args.out, &address.0)?;
                        0
                    }
                    Err(error) => u64::from(error.code()),
                };
                cx.set_ret(status);
            }
            nr::CODE_OF => {
                let contract = read_address(cx, a(0))?;
                let found = match self.ctx.code_of(contract)? {
                    Some(code) => {
                        write(cx, a(1), &code)?;
                        1
                    }
                    None => 0,
                };
                cx.set_ret(found);
            }
            nr::HASH => {
                let kind = u32::try_from(a(0))
                    .ok()
                    .and_then(HashKind::from_id)
                    .ok_or(Error::BadInput)?;
                if a(2) > MAX_HASH_INPUT as u64 {
                    return Err(Error::BadInput);
                }
                let data = read(cx, a(1), a(2))?;
                let digest = self.ctx.hash(kind, &data)?;
                write(cx, a(3), &digest)?;
            }
            nr::VERIFY => {
                if a(1) > MAX_SIGNATURE_LEN as u64 || a(3) > MAX_HASH_INPUT as u64 {
                    return Err(Error::BadInput);
                }
                let signature = read(cx, a(0), a(1))?;
                let message = read(cx, a(2), a(3))?;
                let valid = match self.ctx.verify(&signature, &message)? {
                    Some(signer) => {
                        write(cx, a(4), &signer.0)?;
                        1
                    }
                    None => 0,
                };
                cx.set_ret(valid);
            }
            _ => return Err(Error::Trap), // not part of the interface
        }
        Ok(Flow::Continue)
    }
}

// ── Guest memory ────────────────────────────────────────────────────────

/// Copies `len` bytes out of the contract's memory. The range is checked
/// before anything is allocated, so a huge `len` costs nothing.
fn read(cx: &Ctx<'_>, ptr: u64, len: u64) -> Result<Vec<u8>, Error> {
    Ok(cx.read(ptr, len).map_err(bad)?.to_vec())
}

fn read_array<const N: usize>(cx: &Ctx<'_>, ptr: u64) -> Result<[u8; N], Error> {
    let bytes = cx.read(ptr, N as u64).map_err(bad)?;
    Ok(bytes.try_into().expect("read N bytes"))
}

fn read_address(cx: &Ctx<'_>, ptr: u64) -> Result<Address, Error> {
    Ok(Address(read_array::<ADDRESS_LEN>(cx, ptr)?))
}

/// A storage key from the contract's memory, with the length limit applied.
fn read_key(cx: &Ctx<'_>, ptr: u64, len: u64) -> Result<Vec<u8>, Error> {
    if len > MAX_KEY_LEN as u64 {
        return Err(Error::BadInput);
    }
    read(cx, ptr, len)
}

/// A list of coins in guest memory (`VALUE_ITEM_LEN` bytes each).
fn read_value(cx: &Ctx<'_>, ptr: u64, count: u64) -> Result<Vec<(Asset, u128)>, Error> {
    if count > MAX_VALUE_ITEMS as u64 {
        return Err(Error::BadInput);
    }
    let bytes = read(cx, ptr, count * nr::VALUE_ITEM_LEN as u64)?;
    Ok(bytes
        .chunks_exact(nr::VALUE_ITEM_LEN)
        .map(|item| {
            let asset = u64::from_be_bytes(item[..8].try_into().expect("8 bytes"));
            let amount = u128::from_be_bytes(item[8..].try_into().expect("16 bytes"));
            (Asset(asset), amount)
        })
        .collect())
}

/// Copies bytes into the contract's memory. Out of bounds (or into code) is a
/// trap.
fn write(cx: &mut Ctx<'_>, ptr: u64, bytes: &[u8]) -> Result<(), Error> {
    cx.write(ptr, bytes).map_err(bad)
}

// The address size is part of the interface: `CALLER` writes this many bytes.
const _: () = assert!(ADDRESS_LEN == 20);
