//! The guest side: what `Context` is when a contract runs INSIDE the VM, as
//! an RV64IM program.
//!
//! Contract code is identical to the native version. The only difference is
//! that here every operation is an `ecall` to the host (numbers and layouts in
//! `syscall.rs`), and the host does the real work against the real `State`.
//!
//! This file builds for `riscv64im-unknown-none-elf` (or with `QWILL_GUEST=1`,
//! to type-check on a normal machine, where the `ecall`s are stubs). See
//! `build.rs`.
//!
//! Dev notes:
//! - **Memory is scratch.** Every call gets a fresh machine, so nothing a
//!   contract keeps in a `static` survives. Persistent state goes through
//!   `set`, exactly like the native Context.
//! - **Failures do not come back.** If the host refuses an operation (out of
//!   gas, bad pointer), it stops the guest on the spot. So these methods
//!   return `Ok` in practice; the `Result` is kept so contract code is the same
//!   in both worlds.
//! - `unsafe` appears only at the `ecall`s, and every pointer passed is a live
//!   slice of this guest's own memory.

use crate::error::{Error, Result};
use crate::event::Event;
use crate::event::{MAX_LOG_DATA, MAX_TOPICS};
use crate::key::key;
#[allow(unused_imports)]
use crate::prelude::*;
use crate::syscall::{self as nr, DeployArgs};
use crate::types::{Address, Amount, ADDRESS_LEN, MAX_VALUE_LEN};
use core::marker::PhantomData;

/// Raw `ecall`s. Most contracts never need these: `Context` wraps every one.
/// They are public for tools and tests that must poke the interface directly
/// (for example, to check the VM refuses a bad pointer).
pub mod sys {
    /// Make `ecall` number `nr` with up to seven arguments; returns `a0`.
    ///
    /// # Safety
    /// Every pointer argument must point at memory of this guest that is valid
    /// for the length the call reads or writes.
    #[cfg(target_arch = "riscv64")]
    #[inline(always)]
    pub unsafe fn ecall(nr: u64, a: [u64; 7]) -> u64 {
        let ret;
        // SAFETY: `ecall` hands control to the VM, which only touches the
        // registers listed here and the memory the caller vouched for.
        unsafe {
            core::arch::asm!(
                "ecall",
                inlateout("a0") a[0] => ret,
                in("a1") a[1], in("a2") a[2], in("a3") a[3],
                in("a4") a[4], in("a5") a[5], in("a6") a[6],
                in("a7") nr,
                options(nostack),
            );
        }
        ret
    }

    /// Off RISC-V (type-checking the guest with `QWILL_GUEST=1`) there is no VM.
    ///
    /// # Safety
    /// Never actually called.
    #[cfg(not(target_arch = "riscv64"))]
    pub unsafe fn ecall(nr: u64, _a: [u64; 7]) -> u64 {
        panic!("ecall {nr}: guest code only runs inside the Qwill VM")
    }

    /// The address of a pointer, as the VM sees it.
    #[inline(always)]
    pub fn addr<T>(pointer: *const T) -> u64 {
        pointer as usize as u64
    }

    /// End the call with `code` (0 = success).
    pub fn exit(code: u64) -> ! {
        // SAFETY: no pointers involved.
        unsafe { ecall(crate::syscall::EXIT, [code, 0, 0, 0, 0, 0, 0]) };
        // The VM never resumes after EXIT; if it somehow did, stop hard.
        #[allow(clippy::empty_loop)]
        loop {}
    }
}

use sys::{addr, ecall};

/// `ecall` with the unused argument registers zeroed.
///
/// # Safety
/// As `sys::ecall`.
#[inline(always)]
unsafe fn call_host(n: u64, args: &[u64]) -> u64 {
    let mut a = [0u64; 7];
    a[..args.len()].copy_from_slice(args);
    // SAFETY: forwarded from the caller.
    unsafe { ecall(n, a) }
}

/// A coin or asset, by id (the same as `qwill_contracts::Asset` on the host).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Asset(pub u64);

impl Asset {
    /// The chain's native coin.
    pub const NATIVE: Asset = Asset(0);
}

/// The code a contract runs, by hash.
pub type CodeHash = [u8; 32];

/// The hash functions the host offers (ids as in `HashKind::id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashKind {
    Sha256,
    Sha3_256,
    Keccak256,
    Blake3,
}

impl HashKind {
    const fn id(self) -> u32 {
        match self {
            Self::Sha256 => 0,
            Self::Sha3_256 => 1,
            Self::Keccak256 => 2,
            Self::Blake3 => 3,
        }
    }
}

/// Coins in the layout the host reads: asset id then amount, big-endian.
fn encode_value(value: &[(Asset, Amount)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(value.len() * 24);
    for (asset, amount) in value {
        bytes.extend_from_slice(&asset.0.to_be_bytes());
        bytes.extend_from_slice(&amount.to_be_bytes());
    }
    bytes
}

/// A failure the host reported by code: across the VM boundary only the
/// code travels, so it comes back as `Reverted`.
fn failed(code: u64) -> Error {
    Error::Reverted { code: code as u8 }
}

pub struct Context<'a> {
    _marker: PhantomData<&'a ()>,
}

impl Context<'_> {
    pub fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }

    pub fn caller(&self) -> Address {
        let mut out = [0u8; ADDRESS_LEN];
        // SAFETY: `out` is ADDRESS_LEN bytes of this guest's memory.
        unsafe { call_host(nr::CALLER, &[addr(out.as_mut_ptr())]) };
        Address(out)
    }

    pub fn slot(&self) -> u64 {
        // SAFETY: no pointers involved.
        unsafe { call_host(nr::SLOT, &[]) }
    }

    pub fn get(&self, parts: &[&[u8]]) -> Result<Option<Vec<u8>>> {
        let key = key(parts);
        let mut buffer = [0u8; MAX_VALUE_LEN];
        // SAFETY: both slices are live and the lengths passed are theirs.
        let len = unsafe {
            call_host(
                nr::STORAGE_GET,
                &[
                    addr(key.as_ptr()),
                    key.len() as u64,
                    addr(buffer.as_mut_ptr()),
                    buffer.len() as u64,
                ],
            )
        };
        match len {
            nr::MISSING => Ok(None),
            n => buffer
                .get(..n as usize)
                .map(|bytes| Some(bytes.to_vec()))
                .ok_or(Error::CorruptStorage), // TOO_BIG: cannot happen
        }
    }

    pub fn set(&mut self, parts: &[&[u8]], value: &[u8]) -> Result<()> {
        if value.len() > MAX_VALUE_LEN {
            return Err(Error::ValueTooLarge);
        }
        let key = key(parts);
        // SAFETY: both slices are live and the lengths passed are theirs.
        unsafe {
            call_host(
                nr::STORAGE_SET,
                &[
                    addr(key.as_ptr()),
                    key.len() as u64,
                    addr(value.as_ptr()),
                    value.len() as u64,
                ],
            )
        };
        Ok(())
    }

    pub fn delete(&mut self, parts: &[&[u8]]) -> Result<()> {
        let key = key(parts);
        // SAFETY: the slice is live and the length passed is its own.
        unsafe { call_host(nr::STORAGE_DELETE, &[addr(key.as_ptr()), key.len() as u64]) };
        Ok(())
    }

    pub fn emit(&mut self, event: Event) -> Result<()> {
        let bytes = event.encode();
        // SAFETY: the slice is live and the length passed is its own.
        unsafe { call_host(nr::EMIT, &[addr(bytes.as_ptr()), bytes.len() as u64]) };
        Ok(())
    }

    /// A contract's own event, with up to four topics (see `Event::Log`).
    pub fn log(&mut self, topics: &[[u8; 32]], data: &[u8]) -> Result<()> {
        if topics.len() > MAX_TOPICS || data.len() > MAX_LOG_DATA {
            return Err(Error::BadInput);
        }
        self.emit(Event::Log {
            topics: topics.to_vec(),
            data: data.to_vec(),
        })
    }

    // ── The world outside the contract (see `world.rs` on the host) ────────
    pub fn me(&self) -> Address {
        let mut out = [0u8; ADDRESS_LEN];
        // SAFETY: `out` is ADDRESS_LEN bytes of this guest's memory.
        unsafe { call_host(nr::ME, &[addr(out.as_mut_ptr())]) };
        Address(out)
    }

    pub fn origin(&self) -> Address {
        let mut out = [0u8; ADDRESS_LEN];
        // SAFETY: `out` is ADDRESS_LEN bytes of this guest's memory.
        unsafe { call_host(nr::ORIGIN, &[addr(out.as_mut_ptr())]) };
        Address(out)
    }

    /// Everything that came with this call.
    pub fn values(&self) -> Vec<(Asset, Amount)> {
        // SAFETY: no pointers; then the buffer is exactly as long as the host
        // said it needs.
        let bytes = unsafe {
            let count = call_host(nr::VALUE_COUNT, &[]) as usize;
            let mut bytes = vec![0u8; count * nr::VALUE_ITEM_LEN];
            call_host(nr::VALUE_READ, &[addr(bytes.as_mut_ptr())]);
            bytes
        };
        bytes
            .chunks_exact(nr::VALUE_ITEM_LEN)
            .map(|item| {
                let mut asset = [0u8; 8];
                let mut amount = [0u8; 16];
                asset.copy_from_slice(&item[..8]);
                amount.copy_from_slice(&item[8..]);
                (
                    Asset(u64::from_be_bytes(asset)),
                    u128::from_be_bytes(amount),
                )
            })
            .collect()
    }

    /// How much of `asset` came with this call.
    pub fn value(&self, asset: Asset) -> Amount {
        self.values()
            .into_iter()
            .filter(|(a, _)| *a == asset)
            .map(|(_, amount)| amount)
            .sum()
    }

    pub fn balance(&self, who: Address, asset: Asset) -> Result<Amount> {
        let mut out = [0u8; 16];
        // SAFETY: both buffers are live and the right size.
        unsafe {
            call_host(
                nr::BALANCE,
                &[addr(who.0.as_ptr()), asset.0, addr(out.as_mut_ptr())],
            )
        };
        Ok(u128::from_be_bytes(out))
    }

    /// Sends this contract's own coins.
    pub fn transfer(&mut self, to: Address, asset: Asset, amount: Amount) -> Result<()> {
        let amount = amount.to_be_bytes();
        // SAFETY: both buffers are live and the right size.
        unsafe {
            call_host(
                nr::TRANSFER,
                &[addr(to.0.as_ptr()), asset.0, addr(amount.as_ptr())],
            )
        };
        Ok(())
    }

    /// Calls another contract (see the native `Context::call`). A failure comes
    /// back as `Reverted { code }`, and this contract carries on.
    pub fn call(
        &mut self,
        contract: Address,
        input: &[u8],
        gas: u64,
        value: &[(Asset, Amount)],
    ) -> Result<Vec<u8>> {
        self.invoke(contract, input, gas, value, false)
    }

    /// Calls another contract that may not change anything.
    pub fn view_call(&mut self, contract: Address, input: &[u8], gas: u64) -> Result<Vec<u8>> {
        self.invoke(contract, input, gas, &[], true)
    }

    fn invoke(
        &mut self,
        contract: Address,
        input: &[u8],
        gas: u64,
        value: &[(Asset, Amount)],
        read_only: bool,
    ) -> Result<Vec<u8>> {
        let value_bytes = encode_value(value);
        // SAFETY: every slice is live and the lengths passed are their own.
        let code = unsafe {
            call_host(
                nr::CALL,
                &[
                    addr(contract.0.as_ptr()),
                    addr(input.as_ptr()),
                    input.len() as u64,
                    gas,
                    addr(value_bytes.as_ptr()),
                    value.len() as u64,
                    u64::from(read_only),
                ],
            )
        };
        if code != 0 {
            return Err(failed(code));
        }
        // SAFETY: the buffer is exactly as long as the host said it is.
        Ok(unsafe {
            let mut out = vec![0u8; call_host(nr::RETURN_LEN, &[]) as usize];
            call_host(nr::RETURN_READ, &[addr(out.as_mut_ptr())]);
            out
        })
    }

    /// Makes a new contract running `code` (like CREATE2); see the native one.
    pub fn deploy(
        &mut self,
        code: CodeHash,
        salt: u64,
        init: &[u8],
        gas: u64,
        value: &[(Asset, Amount)],
    ) -> Result<Address> {
        let value_bytes = encode_value(value);
        let mut out = [0u8; ADDRESS_LEN];
        let args = DeployArgs {
            code: addr(code.as_ptr()),
            salt,
            init: addr(init.as_ptr()),
            init_len: init.len() as u64,
            gas,
            value: addr(value_bytes.as_ptr()),
            value_count: value.len() as u64,
            out: addr(out.as_mut_ptr()),
        };
        // SAFETY: `args` and everything it points at are live.
        let status = unsafe { call_host(nr::DEPLOY, &[addr(&args as *const DeployArgs)]) };
        if status != 0 {
            return Err(failed(status));
        }
        Ok(Address(out))
    }

    pub fn code_of(&self, contract: Address) -> Result<Option<CodeHash>> {
        let mut out = [0u8; 32];
        // SAFETY: both buffers are live and the right size.
        let found = unsafe {
            call_host(
                nr::CODE_OF,
                &[addr(contract.0.as_ptr()), addr(out.as_mut_ptr())],
            )
        };
        Ok((found == 1).then_some(out))
    }

    /// Lets other contracts call this one while it is running (see native).
    pub fn allow_reentry(&mut self, allow: bool) -> Result<()> {
        if allow {
            self.set(&[b"qwill/reentry"], &[1])
        } else {
            self.delete(&[b"qwill/reentry"])
        }
    }

    pub fn hash(&self, kind: HashKind, data: &[u8]) -> Result<[u8; 32]> {
        let mut out = [0u8; 32];
        // SAFETY: both buffers are live and the lengths are their own.
        unsafe {
            call_host(
                nr::HASH,
                &[
                    u64::from(kind.id()),
                    addr(data.as_ptr()),
                    data.len() as u64,
                    addr(out.as_mut_ptr()),
                ],
            )
        };
        Ok(out)
    }

    /// Checks a post-quantum signature; who signed it, or `None`.
    pub fn verify(&self, signature: &[u8], message: &[u8]) -> Result<Option<Address>> {
        let mut out = [0u8; ADDRESS_LEN];
        // SAFETY: every slice is live and the lengths passed are their own.
        let valid = unsafe {
            call_host(
                nr::VERIFY,
                &[
                    addr(signature.as_ptr()),
                    signature.len() as u64,
                    addr(message.as_ptr()),
                    message.len() as u64,
                    addr(out.as_mut_ptr()),
                ],
            )
        };
        Ok((valid == 1).then_some(Address(out)))
    }
}

impl Default for Context<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// The body of a contract's `call` function.
///
/// Reads the call data from the host, runs `entry`, and reports back: `0` on
/// success (after writing the result), otherwise the error's code.
///
/// ```ignore
/// #[no_mangle]
/// pub extern "C" fn call() -> i32 {
///     qwill_contracts::run(ManagedToken::dispatch)
/// }
/// ```
pub fn run(entry: fn(&mut Context<'_>, &[u8]) -> Result<Vec<u8>>) -> i32 {
    // SAFETY: no pointers; then the buffer is exactly as long as the host
    // said the input is.
    let input = unsafe {
        let mut input = vec![0u8; call_host(nr::INPUT_LEN, &[]) as usize];
        call_host(nr::INPUT_READ, &[addr(input.as_mut_ptr())]);
        input
    };

    let mut ctx = Context::new();
    match entry(&mut ctx, &input) {
        Ok(output) => {
            // SAFETY: the slice is live and the length passed is its own.
            unsafe {
                call_host(
                    nr::OUTPUT_WRITE,
                    &[addr(output.as_ptr()), output.len() as u64],
                )
            };
            0
        }
        Err(error) => i32::from(error.code()),
    }
}

/// The runtime every contract links: the entry point, the heap, and what a
/// panic does. Only on the real target; a `QWILL_GUEST=1` type-check uses std.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
mod runtime {
    use core::alloc::{GlobalAlloc, Layout};
    use core::cell::UnsafeCell;

    extern "C" {
        /// The contract's entry, generated by `#[contract]` (or written by hand).
        fn call() -> i32;
    }

    /// Where the VM starts: run the contract, hand its code back.
    ///
    /// The VM has already pointed `sp` at the top of memory, 16-byte aligned.
    #[no_mangle]
    pub extern "C" fn _start() -> ! {
        let sp: usize;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mv {}, sp", out(reg) sp, options(nomem, nostack)) };
        // Memory ends on a page boundary and this frame is smaller than a page,
        // so rounding up gives the top. The heap may use everything up to the
        // guard page below the stack.
        let top = (sp + 4095) & !4095;
        let limit =
            top - crate::syscall::STACK_SIZE as usize - crate::syscall::STACK_GUARD as usize;
        // SAFETY: single-threaded, and nothing has allocated yet.
        unsafe { *HEAP.limit.get() = limit };
        // SAFETY: `call` is the contract's own entry, defined by its crate.
        let code = unsafe { call() };
        super::sys::exit(code as u32 as u64)
    }

    /// A panic (including a failed allocation) ends the call as a trap.
    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        // SAFETY: `ebreak` just stops the machine.
        unsafe { core::arch::asm!("ebreak", options(noreturn, nomem, nostack)) }
    }

    /// A bump allocator. Every call runs in fresh memory and lasts
    /// milliseconds, so nothing needs freeing; growing the most recent
    /// allocation happens in place, which is what `Vec` mostly does.
    struct Bump {
        /// Next free byte, or 0 before the first allocation.
        next: UnsafeCell<usize>,
        /// Start of the most recent allocation.
        last: UnsafeCell<usize>,
        /// First byte the heap may not use (the stack guard page).
        limit: UnsafeCell<usize>,
    }

    // SAFETY: a contract runs on one hart with no threads.
    unsafe impl Sync for Bump {}

    extern "C" {
        /// End of the program's data, defined by the linker.
        static _end: u8;
    }

    fn heap_limit() -> usize {
        // SAFETY: single-threaded; set once in `_start`.
        unsafe { *HEAP.limit.get() }
    }

    unsafe impl GlobalAlloc for Bump {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: single-threaded (see `Sync` above).
            let next = unsafe { &mut *self.next.get() };
            if *next == 0 {
                *next = core::ptr::addr_of!(_end) as usize;
            }
            let start = (*next + layout.align() - 1) & !(layout.align() - 1);
            match start.checked_add(layout.size()) {
                Some(end) if end <= heap_limit() => {
                    *next = end;
                    // SAFETY: as above.
                    unsafe { *self.last.get() = start };
                    start as *mut u8
                }
                _ => core::ptr::null_mut(),
            }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
            // Give the space back only if it is the most recent allocation.
            // SAFETY: single-threaded.
            unsafe {
                if ptr as usize == *self.last.get() {
                    *self.next.get() = ptr as usize;
                    *self.last.get() = 0;
                }
            }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: single-threaded.
            unsafe {
                if ptr as usize == *self.last.get() {
                    if let Some(end) = (ptr as usize).checked_add(new_size) {
                        if end <= heap_limit() {
                            *self.next.get() = end;
                            return ptr;
                        }
                    }
                    return core::ptr::null_mut();
                }
                let new = self.alloc(Layout::from_size_align_unchecked(new_size, layout.align()));
                if !new.is_null() {
                    core::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                }
                new
            }
        }
    }

    #[global_allocator]
    static HEAP: Bump = Bump {
        next: UnsafeCell::new(0),
        last: UnsafeCell::new(0),
        limit: UnsafeCell::new(0),
    };
}
