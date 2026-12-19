//! `Vm` and `Program`: load a contract once, call it as often as you like.
//!
//! Dev notes:
//! - **Loading checks everything it can, once.** `Vm::load` refuses a contract
//!   that is too big or that `qwill-rv` will not run: not a 64-bit RISC-V
//!   executable, asks for compressed instructions or hardware floats, has a
//!   segment that is both writable and executable, doesn't fit in
//!   `MAX_MEMORY_BYTES`, or has its entry point outside its code. After that,
//!   a `Program` is safe to call.
//! - **A fresh machine for every call.** Nothing a contract keeps in memory
//!   survives a call. All lasting state goes through storage, same as for a
//!   native contract, so one call can never be affected by an earlier one.
//! - **Calls ride on `State::call`.** The VM does not reimplement atomic
//!   writes, event dropping or gas; it hands `State` a closure that runs the
//!   program against the same `Context` a native contract would get. A VM
//!   contract and a native contract are therefore interchangeable to the rest
//!   of the chain, and the parity tests in `tests/` hold them to it.
//! - **What a contract's failure looks like.** `OutOfGas` if it ran out, `Trap`
//!   if it crashed (panic, bad pointer, illegal instruction, heap exhausted),
//!   `Reverted { code }` if it exited with a code from 1 to 255, and any error
//!   the host itself raised (like `ValueTooLarge`) as that error.

use crate::host::Host;
use crate::settings::{
    INSTRUCTION_COSTS, MACHINE_GAS, MACHINE_GAS_PER_KIB, MAX_INPUT_LEN, MAX_MEMORY_BYTES,
    MAX_PROGRAM_LEN,
};
use qwill_contracts::{Address, Context, Error, Outcome, State};
use qwill_rv::{Config, Machine, Trap};
use std::fmt;
use std::sync::Arc;

/// Why a contract was refused at load time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// More than `MAX_PROGRAM_LEN` bytes.
    TooBig { len: usize },
    /// Not a program the VM runs. The inner error says why.
    Invalid(qwill_rv::LoadError),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooBig { len } => {
                write!(f, "contract is {len} bytes, limit is {MAX_PROGRAM_LEN}")
            }
            Self::Invalid(why) => write!(f, "invalid contract: {why}"),
        }
    }
}

impl std::error::Error for LoadError {}

/// The machine settings every node must share. Build it once, load contracts
/// from it.
#[derive(Clone)]
pub struct Vm {
    config: Config,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    pub fn new() -> Self {
        Self {
            config: Config {
                memory_size: MAX_MEMORY_BYTES as u64,
                costs: INSTRUCTION_COSTS,
                stack_size: Some(qwill_contracts::syscall::STACK_SIZE),
            },
        }
    }

    /// Checks a contract and prepares it to run. See the module notes for what
    /// is checked.
    pub fn load(&self, elf: &[u8]) -> Result<Program, LoadError> {
        if elf.len() > MAX_PROGRAM_LEN {
            return Err(LoadError::TooBig { len: elf.len() });
        }
        Machine::load(elf, &self.config).map_err(LoadError::Invalid)?;
        Ok(Program {
            elf: elf.into(),
            config: self.config.clone(),
        })
    }
}

/// A loaded contract. Cheap to clone and to keep around.
#[derive(Clone)]
pub struct Program {
    elf: Arc<[u8]>,
    config: Config,
}

impl Program {
    /// The ELF bytes it was loaded from.
    pub fn elf(&self) -> &[u8] {
        &self.elf
    }

    /// Runs the contract as `caller` in chain slot `slot`, with up to `gas_limit`
    /// gas, against `state`. Like `State::call`: the writes and events land
    /// only if the contract succeeds. Gas is charged either way.
    pub fn call(
        &self,
        state: &mut State,
        caller: Address,
        slot: u64,
        gas_limit: u64,
        input: &[u8],
    ) -> Outcome<Vec<u8>> {
        state.call(caller, slot, gas_limit, |ctx| self.run(ctx, input))
    }

    /// Like `call`, but never changes `state`. Use it for queries and for
    /// "what would happen if" checks.
    pub fn dry_run(
        &self,
        state: &State,
        caller: Address,
        slot: u64,
        gas_limit: u64,
        input: &[u8],
    ) -> Outcome<Vec<u8>> {
        state.dry_run(caller, slot, gas_limit, |ctx| self.run(ctx, input))
    }

    /// One call: a fresh machine, run once, then thrown away. The chain calls
    /// this with a `Context` from a transaction's journal, so the contract can
    /// call other contracts, move coins and so on.
    pub fn run(&self, ctx: &mut Context<'_>, input: &[u8]) -> Result<Vec<u8>, Error> {
        if input.len() > MAX_INPUT_LEN {
            return Err(Error::BadInput);
        }
        // Pay for the fresh machine before making it (QW-08).
        let kib = (self.elf.len() as u64).div_ceil(1024);
        ctx.consume_gas(MACHINE_GAS + MACHINE_GAS_PER_KIB * kib)?;
        // Checked by `Vm::load`; failing here would mean the bytes changed.
        let mut machine = Machine::load(&self.elf, &self.config).map_err(|_| Error::Trap)?;
        let mut host = Host::new(ctx, input);

        // The machine's gas starts equal to the call's, and `host.rs` keeps
        // the two in step at every ecall.
        let limit = host.ctx.gas_left();
        let ran = machine.run(&mut host, limit);

        // Whatever the contract ran since its last ecall is not billed yet.
        // (On a crash or a timeout this is how its instructions get paid for.)
        let unbilled = host.ctx.gas_left().saturating_sub(machine.gas_left());
        host.ctx.consume_gas(unbilled)?;

        match ran {
            Ok(_) => match host.exit_code {
                Some(0) => Ok(host.output),
                Some(code @ 1..=255) => Err(Error::Reverted { code: code as u8 }),
                _ => Err(Error::Trap), // not a code we defined
            },
            // Running out of gas costs ALL of it, as it does natively (see
            // `Context::consume_gas`); otherwise failing on purpose would be
            // nearly free.
            Err(Trap::OutOfGas { .. }) => {
                host.ctx.consume_gas(host.ctx.gas_left())?;
                Err(Error::OutOfGas)
            }
            // The host refused an operation: end with its own error.
            Err(Trap::Host { .. }) => Err(host.fail.take().unwrap_or(Error::Trap)),
            Err(_) => Err(Error::Trap),
        }
    }
}
