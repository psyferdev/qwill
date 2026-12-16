//! Reading a contract's ABI manifest out of its ELF file.
//!
//! A contract can describe itself: its methods (names, argument and result
//! types, whether they take coins or only read) and its events, as JSON in an
//! ELF section named `.qwill_abi`. The `#[contract]` macro writes it; anyone
//! can, by hand. Explorers, wallets and the CLI read it to build call forms,
//! encode arguments and decode logs.
//!
//! Dev notes:
//! - The manifest is a description, not a rule: the chain never reads it to
//!   decide anything, and a contract without one works the same. The node only
//!   checks it is UTF-8 and at most `MAX_ABI_LEN` bytes, and keeps it with
//!   the code.
//! - This is a minimal reader of the ELF section table, not a validator:
//!   `Vm::load` validates. Every offset is checked, so any bytes are safe to
//!   pass.

/// The ELF section a contract's ABI lives in.
pub const ABI_SECTION: &str = ".qwill_abi";
/// The largest manifest the node keeps.
pub const MAX_ABI_LEN: usize = 16 * 1024;

/// `sh_type` of a section with no bytes in the file (`.bss`).
const SHT_NOBITS: u32 = 8;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}
fn u64_at(b: &[u8], at: usize) -> Option<usize> {
    let v = u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?);
    usize::try_from(v).ok()
}

/// The bytes of the section called `name` in a 64-bit little-endian ELF file.
pub fn section<'e>(elf: &'e [u8], name: &str) -> Option<&'e [u8]> {
    if elf.len() < 64 || &elf[..4] != b"\x7fELF" || elf[4] != 2 || elf[5] != 1 {
        return None;
    }
    let shoff = u64_at(elf, 40)?;
    let shentsize = usize::from(u16_at(elf, 58)?);
    let shnum = usize::from(u16_at(elf, 60)?);
    let shstrndx = usize::from(u16_at(elf, 62)?);
    if shentsize < 64 {
        return None;
    }
    let header = |i: usize| shoff.checked_add(i.checked_mul(shentsize)?);
    let field = |i: usize, off: usize| header(i)?.checked_add(off);
    let names_at = u64_at(elf, field(shstrndx, 24)?)?;
    let names_len = u64_at(elf, field(shstrndx, 32)?)?;
    let names = elf.get(names_at..names_at.checked_add(names_len)?)?;

    // Each section's name is compared over `name` and its NUL only, never
    // scanned to the end of the table: a crafted file with thousands of
    // sections and one long name made this quadratic (QW-26).
    let wanted = name.len();
    for i in 0..shnum {
        let name_at = u32_at(elf, header(i)?)? as usize;
        let Some(this) = name_at
            .checked_add(wanted + 1)
            .and_then(|end| names.get(name_at..end))
        else {
            continue;
        };
        if &this[..wanted] != name.as_bytes() || this[wanted] != 0 {
            continue;
        }
        if u32_at(elf, field(i, 4)?)? == SHT_NOBITS {
            return None;
        }
        let at = u64_at(elf, field(i, 24)?)?;
        let len = u64_at(elf, field(i, 32)?)?;
        return elf.get(at..at.checked_add(len)?);
    }
    None
}

/// A contract's ABI manifest, if it has a usable one.
pub fn abi_of(elf: &[u8]) -> Option<String> {
    let bytes = section(elf, ABI_SECTION)?;
    if bytes.len() > MAX_ABI_LEN {
        return None;
    }
    String::from_utf8(bytes.to_vec()).ok()
}
