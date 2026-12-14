//! A strict ELF64 loader for RV64IM programs.
//!
//! Only what a statically linked `riscv64im-unknown-none-elf` binary needs:
//! the file header and `PT_LOAD` segments. Everything else is ignored, and
//! anything suspicious is refused: wrong machine, compressed or floating-point
//! ABI flags, segments that are both writable and executable, overlaps, or
//! segments outside memory.

use crate::memory::{Memory, Perm};
use std::fmt;

const EM_RISCV: u16 = 243;
const ET_EXEC: u16 = 2;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
/// `e_flags`: the program uses compressed instructions.
const EF_RISCV_RVC: u32 = 0x1;
/// `e_flags`: the floating-point ABI bits (0 = soft float).
const EF_RISCV_FLOAT_ABI: u32 = 0x6;
/// `e_flags`: the RV32E/RV64E embedded ABI.
const EF_RISCV_RVE: u32 = 0x8;

/// Most `PT_LOAD` segments we accept. Real programs have three or four.
const MAX_SEGMENTS: usize = 16;

/// Why a program could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// Not an ELF file, or the header is cut short.
    NotElf,
    /// ELF, but not 64-bit little-endian RISC-V.
    WrongMachine,
    /// Not a statically linked executable.
    NotExecutable,
    /// Asks for compressed instructions, hardware floats, or the E ABI.
    UnsupportedFlags(u32),
    /// A header points outside the file.
    Truncated,
    /// No `PT_LOAD` segments, or too many.
    BadSegmentCount(usize),
    /// A segment is both writable and executable.
    WritableCode { addr: u64 },
    /// A segment starts in the guard page or ends past memory.
    SegmentOutOfRange { addr: u64, len: u64 },
    /// Two segments claim the same bytes.
    OverlappingSegments { addr: u64 },
    /// The entry point is not inside executable code, or not 4-byte aligned.
    BadEntry(u64),
    /// The configured memory size is not allowed.
    BadMemorySize(u64),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::NotElf => write!(f, "not an ELF file"),
            LoadError::WrongMachine => write!(f, "not a 64-bit little-endian RISC-V program"),
            LoadError::NotExecutable => write!(f, "not a statically linked executable"),
            LoadError::UnsupportedFlags(x) => write!(
                f,
                "the program asks for features Qwill doesn't run (ELF flags {x:#x}); build it for riscv64im-unknown-none-elf"
            ),
            LoadError::Truncated => write!(f, "the ELF file is cut short"),
            LoadError::BadSegmentCount(n) => write!(f, "{n} loadable segments (want 1..={MAX_SEGMENTS})"),
            LoadError::WritableCode { addr } => write!(f, "segment at {addr:#x} is both writable and executable"),
            LoadError::SegmentOutOfRange { addr, len } => {
                write!(f, "segment at {addr:#x} ({len} bytes) is outside memory")
            }
            LoadError::OverlappingSegments { addr } => write!(f, "segment at {addr:#x} overlaps another"),
            LoadError::BadEntry(a) => write!(f, "entry point {a:#x} is not in code"),
            LoadError::BadMemorySize(s) => write!(f, "memory size {s} is not allowed"),
        }
    }
}

impl std::error::Error for LoadError {}

fn u16_at(b: &[u8], off: usize) -> Result<u16, LoadError> {
    let s = b
        .get(off..off.checked_add(2).ok_or(LoadError::Truncated)?)
        .ok_or(LoadError::Truncated)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], off: usize) -> Result<u32, LoadError> {
    let s = b
        .get(off..off.checked_add(4).ok_or(LoadError::Truncated)?)
        .ok_or(LoadError::Truncated)?;
    Ok(u32::from_le_bytes(s.try_into().unwrap()))
}

fn u64_at(b: &[u8], off: usize) -> Result<u64, LoadError> {
    let s = b
        .get(off..off.checked_add(8).ok_or(LoadError::Truncated)?)
        .ok_or(LoadError::Truncated)?;
    Ok(u64::from_le_bytes(s.try_into().unwrap()))
}

/// Check `elf`, map its segments into fresh memory, and return the memory and
/// the entry point.
pub(crate) fn load(
    elf: &[u8],
    memory_size: u64,
    stack_size: Option<u64>,
) -> Result<(Memory, u64), LoadError> {
    if elf.len() < 64 || &elf[..4] != b"\x7fELF" {
        return Err(LoadError::NotElf);
    }
    // EI_CLASS = 2 (64-bit), EI_DATA = 1 (little-endian).
    if elf[4] != 2 || elf[5] != 1 || u16_at(elf, 18)? != EM_RISCV {
        return Err(LoadError::WrongMachine);
    }
    if u16_at(elf, 16)? != ET_EXEC {
        return Err(LoadError::NotExecutable);
    }
    let flags = u32_at(elf, 48)?;
    if flags & (EF_RISCV_RVC | EF_RISCV_FLOAT_ABI | EF_RISCV_RVE) != 0 {
        return Err(LoadError::UnsupportedFlags(flags));
    }

    let entry = u64_at(elf, 24)?;
    let phoff = u64_at(elf, 32)?;
    let phentsize = u16_at(elf, 54)? as usize;
    let phnum = u16_at(elf, 56)? as usize;
    if phentsize < 56 {
        return Err(LoadError::Truncated);
    }

    let mut mem = Memory::new(memory_size, stack_size)?;
    let mut loads = 0usize;
    let mut entry_in_code = false;

    for i in 0..phnum {
        let off = usize::try_from(phoff)
            .ok()
            .and_then(|p| p.checked_add(i.checked_mul(phentsize)?))
            .ok_or(LoadError::Truncated)?;
        // The whole 56-byte header must be in the file, so the field offsets
        // below can't overflow.
        if off.checked_add(56).is_none_or(|end| end > elf.len()) {
            return Err(LoadError::Truncated);
        }
        if u32_at(elf, off)? != PT_LOAD {
            continue;
        }
        loads += 1;
        if loads > MAX_SEGMENTS {
            return Err(LoadError::BadSegmentCount(loads));
        }
        let pflags = u32_at(elf, off + 4)?;
        let file_off = u64_at(elf, off + 8)?;
        let vaddr = u64_at(elf, off + 16)?;
        let file_len = u64_at(elf, off + 32)?;
        let mem_len = u64_at(elf, off + 40)?;

        let perm = match (pflags & PF_W != 0, pflags & PF_X != 0) {
            (true, true) => return Err(LoadError::WritableCode { addr: vaddr }),
            (false, true) => Perm::RX,
            (true, false) => Perm::RW,
            (false, false) => Perm::R,
        };
        let data = usize::try_from(file_off)
            .ok()
            .zip(usize::try_from(file_len).ok())
            .and_then(|(s, n)| elf.get(s..s.checked_add(n)?))
            .ok_or(LoadError::Truncated)?;
        mem.map(vaddr, data, mem_len, perm)?;

        if perm == Perm::RX
            && entry >= vaddr
            && entry.checked_add(4).is_some_and(|e| e <= vaddr + mem_len)
        {
            entry_in_code = true;
        }
    }

    if loads == 0 {
        return Err(LoadError::BadSegmentCount(0));
    }
    if !entry_in_code || !entry.is_multiple_of(4) {
        return Err(LoadError::BadEntry(entry));
    }
    Ok((mem, entry))
}
