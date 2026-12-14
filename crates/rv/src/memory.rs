//! A machine's memory: one flat, bounds-checked byte array with W^X.
//!
//! Layout, low to high:
//!
//! ```text
//! 0 ............ GUARD   never mapped: catches null and near-null pointers
//! GUARD ........ size    readable; writable except code and read-only data;
//!                        executable only where the ELF put code
//! ```
//!
//! Everything the ELF doesn't claim (heap, stack) is read-write and not
//! executable. The stack pointer starts at `size`.
//!
//! With a stack size configured, one more page is never mapped: the one just
//! below the stack, so a stack overflow faults instead of overwriting the heap.
//!
//! ```text
//! ... heap ... | guard page | stack (stack_size) | size
//! ```

use crate::elf::LoadError;
use crate::MAX_MEMORY;

/// Addresses below this are never mapped.
pub const GUARD: u64 = 0x1000;

/// Permissions of a mapped segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Perm {
    /// Read-only data.
    R,
    /// Read-write data.
    RW,
    /// Code: readable and executable, never writable.
    RX,
}

/// A machine's address space.
pub struct Memory {
    bytes: Vec<u8>,
    /// `[start, end)` ranges that may not be written (code and read-only data).
    readonly: Vec<(u64, u64)>,
    /// `[start, end)` ranges that may be executed (code only).
    exec: Vec<(u64, u64)>,
    /// Every mapped segment, to refuse overlaps.
    mapped: Vec<(u64, u64)>,
    /// `[start, end)` never mapped: the page below the stack, if configured.
    stack_guard: Option<(u64, u64)>,
}

impl Memory {
    /// Zeroed memory of `size` bytes. `size` must be a multiple of 4 KiB,
    /// above the guard page, and at most [`MAX_MEMORY`]. With `stack_size`, the
    /// page below the top `stack_size` bytes is left unmapped.
    pub fn new(size: u64, stack_size: Option<u64>) -> Result<Memory, LoadError> {
        if size <= GUARD || size > MAX_MEMORY || !size.is_multiple_of(4096) {
            return Err(LoadError::BadMemorySize(size));
        }
        let stack_guard = match stack_size {
            None => None,
            Some(stack) => {
                let end = size
                    .checked_sub(stack)
                    .filter(|_| stack.is_multiple_of(4096));
                match end.and_then(|end| Some((end.checked_sub(GUARD)?, end))) {
                    Some((start, end)) if start >= 2 * GUARD => Some((start, end)),
                    _ => return Err(LoadError::BadMemorySize(size)),
                }
            }
        };
        Ok(Memory {
            bytes: vec![0; size as usize],
            readonly: Vec::new(),
            exec: Vec::new(),
            // Recorded as mapped, so no ELF segment may claim the guard page.
            mapped: stack_guard.into_iter().collect(),
            stack_guard,
        })
    }

    /// Total size in bytes.
    pub fn size(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// Map a segment: copy `data` to `addr`, reserve `mem_len` bytes (the rest
    /// stays zero, as `.bss` expects), and record its permissions.
    pub(crate) fn map(
        &mut self,
        addr: u64,
        data: &[u8],
        mem_len: u64,
        perm: Perm,
    ) -> Result<(), LoadError> {
        let end = addr
            .checked_add(mem_len)
            .ok_or(LoadError::SegmentOutOfRange { addr, len: mem_len })?;
        if addr < GUARD || end > self.size() || (data.len() as u64) > mem_len {
            return Err(LoadError::SegmentOutOfRange { addr, len: mem_len });
        }
        if mem_len == 0 {
            return Ok(());
        }
        if self.mapped.iter().any(|&(s, e)| addr < e && s < end) {
            return Err(LoadError::OverlappingSegments { addr });
        }
        self.bytes[addr as usize..addr as usize + data.len()].copy_from_slice(data);
        self.mapped.push((addr, end));
        match perm {
            Perm::R => self.readonly.push((addr, end)),
            Perm::RX => {
                self.readonly.push((addr, end));
                self.exec.push((addr, end));
            }
            Perm::RW => {}
        }
        Ok(())
    }

    /// `[addr, addr + len)` if it is entirely readable.
    fn readable(&self, addr: u64, len: u64) -> Option<(usize, usize)> {
        let end = addr.checked_add(len)?;
        if addr < GUARD || end > self.size() {
            return None;
        }
        if let Some((s, e)) = self.stack_guard {
            if addr < e && s < end {
                return None;
            }
        }
        Some((addr as usize, end as usize))
    }

    /// `[addr, addr + len)` if it is entirely writable.
    fn writable(&self, addr: u64, len: u64) -> Option<(usize, usize)> {
        let range = self.readable(addr, len)?;
        let end = addr + len;
        if self.readonly.iter().any(|&(s, e)| addr < e && s < end) {
            return None;
        }
        Some(range)
    }

    /// Borrow `len` readable bytes at `addr`.
    ///
    /// Zero bytes are always readable, at any address: Rust (and C) hand out
    /// a dangling, non-null pointer for an empty slice, and touching no memory
    /// can't fault.
    pub fn slice(&self, addr: u64, len: u64) -> Option<&[u8]> {
        if len == 0 {
            return Some(&[]);
        }
        let (s, e) = self.readable(addr, len)?;
        Some(&self.bytes[s..e])
    }

    /// Write `data` at `addr` if every byte is writable. Writing nothing
    /// always succeeds (see [`Memory::slice`]).
    pub fn write(&mut self, addr: u64, data: &[u8]) -> Option<()> {
        if data.is_empty() {
            return Some(());
        }
        let (s, e) = self.writable(addr, data.len() as u64)?;
        self.bytes[s..e].copy_from_slice(data);
        Some(())
    }

    /// Load an `n`-byte little-endian value (n = 1, 2, 4 or 8), zero-extended.
    #[inline]
    pub(crate) fn load(&self, addr: u64, n: u64) -> Option<u64> {
        let (s, e) = self.readable(addr, n)?;
        let mut buf = [0u8; 8];
        buf[..n as usize].copy_from_slice(&self.bytes[s..e]);
        Some(u64::from_le_bytes(buf))
    }

    /// Store the low `n` bytes of `value`, little-endian.
    #[inline]
    pub(crate) fn store(&mut self, addr: u64, n: u64, value: u64) -> Option<()> {
        let (s, e) = self.writable(addr, n)?;
        self.bytes[s..e].copy_from_slice(&value.to_le_bytes()[..n as usize]);
        Some(())
    }

    /// The instruction word at `pc`, if `pc` is inside executable code.
    #[inline]
    pub(crate) fn fetch(&self, pc: u64) -> Option<u32> {
        let end = pc.checked_add(4)?;
        if !self.exec.iter().any(|&(s, e)| pc >= s && end <= e) {
            return None;
        }
        let i = pc as usize;
        Some(u32::from_le_bytes([
            self.bytes[i],
            self.bytes[i + 1],
            self.bytes[i + 2],
            self.bytes[i + 3],
        ]))
    }
}
