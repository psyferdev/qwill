//! `qwill-rv`: a small, deterministic, gas-metered RV64IM interpreter.
//!
//! Qwill's runtime and contracts are ordinary 64-bit RISC-V ELF files built
//! from Rust. This crate runs them.
//!
//! ```ignore
//! let mut m = Machine::load(&elf_bytes, &Config::default())?;
//! let end = m.run(&mut my_host, 1_000_000)?;     // gas limit
//! println!("used {} gas", end.gas_used);
//! ```
//!
//! # What it promises
//!
//! - **Determinism.** Integer instructions only (RV64I + M). Every result,
//!   including division by zero and overflow, follows the RISC-V spec exactly,
//!   so every node gets the same answer.
//! - **Containment.** Every memory access is bounds-checked. Address 0 to
//!   [`GUARD`] is never mapped. Code can't be written to, and data can't be run
//!   (W^X). No `unsafe` in this crate.
//! - **Metering.** Each instruction costs gas before it runs (see [`Costs`]).
//!   Running out stops the machine with [`Trap::OutOfGas`].
//! - **One way out.** `ecall` hands control to your [`Host`]: the call number is
//!   in `a7`, arguments in `a0..a5`, results go back in `a0`/`a1`. The host
//!   decides whether the machine keeps running or halts.
//!
//! # What it refuses
//!
//! Compressed instructions (C), atomics (A), floating point (F/D), CSRs,
//! `fence.i`, misaligned loads, stores and jumps, and ELF files that ask for any
//! of those. Each is a [`Trap`] or a [`LoadError`], never undefined behaviour.

#![forbid(unsafe_code)]

mod elf;
mod exec;
mod memory;

pub use elf::LoadError;
pub use memory::{Memory, GUARD};

use std::fmt;

/// Register numbers by ABI name, for hosts reading arguments.
pub mod reg {
    pub const ZERO: usize = 0;
    pub const RA: usize = 1;
    pub const SP: usize = 2;
    pub const A0: usize = 10;
    pub const A1: usize = 11;
    pub const A7: usize = 17;
}

/// How a machine is set up before it runs.
#[derive(Clone, Debug)]
pub struct Config {
    /// Total addressable memory in bytes (code, data, heap and stack). Addresses
    /// run from 0 to `memory_size`; the stack starts at the top and grows down.
    pub memory_size: u64,
    /// Gas prices per instruction class.
    pub costs: Costs,
    /// If set, the stack gets this many bytes at the top of memory, with an
    /// unmapped [`GUARD`]-sized page right below it. A stack that grows past
    /// its size then faults instead of running into the heap. Must be a
    /// multiple of 4 KiB.
    pub stack_size: Option<u64>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            memory_size: 4 << 20,
            costs: Costs::default(),
            stack_size: None,
        }
    }
}

/// Largest memory a machine may have. Keeps a hostile config from asking the
/// node for gigabytes.
pub const MAX_MEMORY: u64 = 256 << 20;

/// Gas price of each instruction class. Charged before the instruction runs.
///
/// The defaults roughly follow how much work each class is for a real CPU and
/// for a prover: division is the expensive one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Costs {
    /// Arithmetic, logic, shifts, compares, `lui`, `auipc`.
    pub alu: u64,
    /// Branches and jumps.
    pub branch: u64,
    /// Loads and stores.
    pub memory: u64,
    /// `mul`, `mulh*`, `mulw`.
    pub mul: u64,
    /// `div*`, `rem*`.
    pub div: u64,
    /// The `ecall` instruction itself; the host charges for the work it does.
    pub ecall: u64,
}

impl Default for Costs {
    fn default() -> Self {
        Costs {
            alu: 1,
            branch: 1,
            memory: 2,
            mul: 3,
            div: 8,
            ecall: 10,
        }
    }
}

/// Why a machine stopped without the host asking it to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trap {
    /// The gas limit was reached. The instruction at `pc` did not run.
    OutOfGas { pc: u64 },
    /// Fetching an instruction from an address that is not executable code.
    FetchFault { pc: u64 },
    /// A load from an unmapped or out-of-range address.
    LoadFault { pc: u64, addr: u64 },
    /// A store to an unmapped, out-of-range, or read-only address.
    StoreFault { pc: u64, addr: u64 },
    /// A load, store or jump target that is not aligned to its size.
    Misaligned { pc: u64, addr: u64 },
    /// An instruction outside RV64IM (or a malformed one).
    IllegalInstruction { pc: u64, word: u32 },
    /// The program hit `ebreak` (usually a Rust `panic` or `abort`).
    Breakpoint { pc: u64 },
    /// The host stopped the machine with its own error.
    Host { pc: u64, message: String },
}

impl Trap {
    /// The program counter where the machine stopped.
    pub fn pc(&self) -> u64 {
        match self {
            Trap::OutOfGas { pc }
            | Trap::FetchFault { pc }
            | Trap::LoadFault { pc, .. }
            | Trap::StoreFault { pc, .. }
            | Trap::Misaligned { pc, .. }
            | Trap::IllegalInstruction { pc, .. }
            | Trap::Breakpoint { pc }
            | Trap::Host { pc, .. } => *pc,
        }
    }
}

impl fmt::Display for Trap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Trap::OutOfGas { pc } => write!(f, "out of gas at {pc:#x}"),
            Trap::FetchFault { pc } => write!(f, "no code at {pc:#x}"),
            Trap::LoadFault { pc, addr } => write!(f, "bad load from {addr:#x} at {pc:#x}"),
            Trap::StoreFault { pc, addr } => write!(f, "bad store to {addr:#x} at {pc:#x}"),
            Trap::Misaligned { pc, addr } => write!(f, "misaligned access to {addr:#x} at {pc:#x}"),
            Trap::IllegalInstruction { pc, word } => {
                write!(f, "illegal instruction {word:#010x} at {pc:#x}")
            }
            Trap::Breakpoint { pc } => write!(f, "ebreak at {pc:#x}"),
            Trap::Host { pc, message } => write!(f, "host error at {pc:#x}: {message}"),
        }
    }
}

impl std::error::Error for Trap {}

/// What the host wants after handling an `ecall`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Resume at the instruction after `ecall`.
    Continue,
    /// Stop the machine; [`Machine::run`] returns `Ok`.
    Halt,
}

/// The outside world, as the program sees it through `ecall`.
pub trait Host {
    /// Handle one `ecall`. Read the call number with [`Ctx::call`], arguments
    /// with [`Ctx::arg`], and answer with [`Ctx::set_ret`]. Charge for the work
    /// with [`Ctx::charge`]. Return an error to stop the machine.
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String>;
}

/// The machine as a host sees it during an `ecall`.
pub struct Ctx<'a> {
    regs: &'a mut [u64; 32],
    mem: &'a mut Memory,
    gas_left: &'a mut u64,
}

impl Ctx<'_> {
    /// The call number (`a7`).
    pub fn call(&self) -> u64 {
        self.regs[reg::A7]
    }

    /// Argument `i` (0..=6 means `a0..a6`; `a7` holds the call number).
    ///
    /// # Panics
    /// If `i > 6`: a bug in the host, not something a program can cause.
    pub fn arg(&self, i: usize) -> u64 {
        assert!(i <= 6, "ecall arguments are a0..a6");
        self.regs[reg::A0 + i]
    }

    /// Set the first result register (`a0`).
    pub fn set_ret(&mut self, value: u64) {
        self.regs[reg::A0] = value;
    }

    /// Set the second result register (`a1`).
    pub fn set_ret2(&mut self, value: u64) {
        self.regs[reg::A1] = value;
    }

    /// Gas still available.
    pub fn gas_left(&self) -> u64 {
        *self.gas_left
    }

    /// Spend gas for work done by the host. Fails (without spending) if there
    /// isn't enough; return that error from [`Host::ecall`] to stop the machine.
    pub fn charge(&mut self, gas: u64) -> Result<(), String> {
        if gas > *self.gas_left {
            *self.gas_left = 0;
            return Err(OUT_OF_GAS.into());
        }
        *self.gas_left -= gas;
        Ok(())
    }

    /// Borrow `len` bytes of program memory at `addr`.
    pub fn read(&self, addr: u64, len: u64) -> Result<&[u8], String> {
        self.mem
            .slice(addr, len)
            .ok_or_else(|| format!("bad read of {len} bytes at {addr:#x}"))
    }

    /// Write `data` into program memory at `addr`. Code pages are read-only to
    /// the host too.
    pub fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), String> {
        self.mem
            .write(addr, data)
            .ok_or_else(|| format!("bad write of {} bytes at {addr:#x}", data.len()))
    }
}

/// The message [`Ctx::charge`] fails with; [`Machine::run`] turns it into
/// [`Trap::OutOfGas`].
const OUT_OF_GAS: &str = "out of gas";

/// How a successful run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Halted {
    /// Gas spent by instructions and by the host.
    pub gas_used: u64,
    /// Instructions executed (for metrics; gas is what's billed).
    pub instructions: u64,
}

/// One RV64IM hart with its own memory.
pub struct Machine {
    regs: [u64; 32],
    pc: u64,
    mem: Memory,
    costs: Costs,
    instructions: u64,
    gas_left: u64,
}

impl Machine {
    /// Load an ELF file: check it, map its segments, point `sp` at the top of
    /// memory and `pc` at the entry point.
    pub fn load(elf: &[u8], config: &Config) -> Result<Machine, LoadError> {
        let (mem, entry) = elf::load(elf, config.memory_size, config.stack_size)?;
        Ok(Machine::with_memory(mem, entry, config.costs))
    }

    /// A machine running raw instruction words placed at `addr` (for tests and
    /// tiny hand-written programs).
    pub fn from_words(words: &[u32], addr: u64, config: &Config) -> Result<Machine, LoadError> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut mem = Memory::new(config.memory_size, config.stack_size)?;
        mem.map(addr, &bytes, bytes.len() as u64, memory::Perm::RX)?;
        Ok(Machine::with_memory(mem, addr, config.costs))
    }

    fn with_memory(mem: Memory, entry: u64, costs: Costs) -> Machine {
        let mut regs = [0u64; 32];
        // The stack grows down from the top of memory, 16-byte aligned as the
        // RISC-V ABI requires.
        regs[reg::SP] = mem.size() & !15;
        Machine {
            regs,
            pc: entry,
            mem,
            costs,
            instructions: 0,
            gas_left: 0,
        }
    }

    /// Run until the host halts the machine or it traps, spending at most
    /// `gas_limit`.
    ///
    /// However it ends, [`Machine::gas_left`] tells you what is left.
    pub fn run(&mut self, host: &mut impl Host, gas_limit: u64) -> Result<Halted, Trap> {
        let mut gas_left = gas_limit;
        let ended = self.run_inner(host, gas_limit, &mut gas_left);
        self.gas_left = gas_left;
        ended
    }

    fn run_inner(
        &mut self,
        host: &mut impl Host,
        gas_limit: u64,
        gas_left: &mut u64,
    ) -> Result<Halted, Trap> {
        let start = self.instructions;
        loop {
            match exec::step(self, gas_left)? {
                exec::Step::Next => {}
                exec::Step::Ecall => {
                    let mut cx = Ctx {
                        regs: &mut self.regs,
                        mem: &mut self.mem,
                        gas_left: &mut *gas_left,
                    };
                    let flow = host.ecall(&mut cx).map_err(|message| {
                        if message == OUT_OF_GAS {
                            Trap::OutOfGas { pc: self.pc }
                        } else {
                            Trap::Host {
                                pc: self.pc,
                                message,
                            }
                        }
                    })?;
                    self.regs[0] = 0; // a host may not make x0 non-zero
                    self.pc = self.pc.wrapping_add(4);
                    if flow == Flow::Halt {
                        return Ok(Halted {
                            gas_used: gas_limit - *gas_left,
                            instructions: self.instructions - start,
                        });
                    }
                }
            }
        }
    }

    /// Gas left when the last [`Machine::run`] ended, however it ended. An
    /// out-of-gas trap leaves what the failing instruction could not cover.
    pub fn gas_left(&self) -> u64 {
        self.gas_left
    }

    /// Register `i` (0..32).
    pub fn reg(&self, i: usize) -> u64 {
        self.regs[i]
    }

    /// Set register `i`. Writes to `x0` are ignored.
    pub fn set_reg(&mut self, i: usize, value: u64) {
        if i != 0 {
            self.regs[i] = value;
        }
    }

    /// The program counter.
    pub fn pc(&self) -> u64 {
        self.pc
    }

    /// The machine's memory, e.g. to place input before a run.
    pub fn memory(&self) -> &Memory {
        &self.mem
    }

    /// Mutable memory (same W^X rules as the program).
    pub fn memory_mut(&mut self) -> &mut Memory {
        &mut self.mem
    }
}
