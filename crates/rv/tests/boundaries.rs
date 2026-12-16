//! Edge-of-range tests for the loader, memory and host interface: each check
//! is tested just inside and just outside its limit. Mutation testing in the
//! December 2026 security review (QW-32) found these comparisons could be
//! flipped without any test noticing.

use qwill_rv::{Config, Ctx, Flow, Host, LoadError, Machine, Trap, GUARD};

const MEM: u64 = 4 << 20; // Config::default().memory_size
const CODE: u64 = 0x1_0000;
const ECALL: u32 = 0x0000_0073;

const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    ((imm as u32 & 0xfff) << 20) | (rs1 << 15) | (rd << 7) | 0x13
}

/// One loadable segment: where, what bytes, how much memory, which flags.
struct Seg {
    vaddr: u64,
    data: Vec<u8>,
    mem_len: u64,
    flags: u32,
}

fn code_seg(words: &[u32]) -> Seg {
    let data: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    Seg {
        vaddr: CODE,
        mem_len: data.len() as u64,
        data,
        flags: PF_R | PF_X,
    }
}

/// A minimal ELF64 RISC-V executable with these segments.
fn elf(segs: &[Seg], entry: u64, eflags: u32, phentsize: u16) -> Vec<u8> {
    let phoff = 64u64;
    let mut f = vec![0u8; 64];
    f[..4].copy_from_slice(b"\x7fELF");
    f[4] = 2;
    f[5] = 1;
    f[6] = 1;
    f[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    f[18..20].copy_from_slice(&243u16.to_le_bytes()); // EM_RISCV
    f[20..24].copy_from_slice(&1u32.to_le_bytes());
    f[24..32].copy_from_slice(&entry.to_le_bytes());
    f[32..40].copy_from_slice(&phoff.to_le_bytes());
    f[48..52].copy_from_slice(&eflags.to_le_bytes());
    f[52..54].copy_from_slice(&64u16.to_le_bytes());
    f[54..56].copy_from_slice(&phentsize.to_le_bytes());
    f[56..58].copy_from_slice(&(segs.len() as u16).to_le_bytes());
    let headers = usize::from(phentsize.max(56)) * segs.len();
    let mut data_at = 64 + headers as u64;
    let mut body = Vec::new();
    for seg in segs {
        let mut h = vec![0u8; usize::from(phentsize.max(56))];
        h[..4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        h[4..8].copy_from_slice(&seg.flags.to_le_bytes());
        h[8..16].copy_from_slice(&data_at.to_le_bytes());
        h[16..24].copy_from_slice(&seg.vaddr.to_le_bytes());
        h[24..32].copy_from_slice(&seg.vaddr.to_le_bytes());
        h[32..40].copy_from_slice(&(seg.data.len() as u64).to_le_bytes());
        h[40..48].copy_from_slice(&seg.mem_len.to_le_bytes());
        f.extend_from_slice(&h);
        body.extend_from_slice(&seg.data);
        data_at += seg.data.len() as u64;
    }
    f.extend_from_slice(&body);
    f
}

fn load(segs: &[Seg], entry: u64) -> Result<Machine, LoadError> {
    Machine::load(&elf(segs, entry, 0, 56), &Config::default())
}

fn halt() -> Vec<u32> {
    vec![addi(17, 0, 0), ECALL]
}

#[test]
fn a_well_formed_program_loads() {
    assert!(load(&[code_seg(&halt())], CODE).is_ok());
}

#[test]
fn program_header_size_and_flags_are_checked() {
    let good = elf(&[code_seg(&halt())], CODE, 0, 56);
    assert!(Machine::load(&good, &Config::default()).is_ok());
    // A larger entry size is allowed; a smaller one is not.
    let wide = elf(&[code_seg(&halt())], CODE, 0, 64);
    assert!(Machine::load(&wide, &Config::default()).is_ok());
    let mut narrow = good.clone();
    narrow[54..56].copy_from_slice(&55u16.to_le_bytes());
    assert_eq!(
        Machine::load(&narrow, &Config::default()).err(),
        Some(LoadError::Truncated)
    );
    // Each refused flag on its own.
    for flag in [0x1u32, 0x2, 0x4, 0x8] {
        let e = elf(&[code_seg(&halt())], CODE, flag, 56);
        assert_eq!(
            Machine::load(&e, &Config::default()).err(),
            Some(LoadError::UnsupportedFlags(flag)),
            "flag {flag:#x}"
        );
    }
    // An unrelated flag bit (TSO) is fine.
    let e = elf(&[code_seg(&halt())], CODE, 0x10, 56);
    assert!(Machine::load(&e, &Config::default()).is_ok());
}

#[test]
fn segments_must_stay_between_the_guard_page_and_the_top() {
    let data = |vaddr: u64, len: u64| Seg {
        vaddr,
        data: vec![7; len as usize],
        mem_len: len,
        flags: PF_R | PF_W,
    };
    // Starting exactly at the guard's end is fine; one byte into it is not.
    assert!(load(&[code_seg(&halt()), data(GUARD, 16)], CODE).is_ok());
    assert!(matches!(
        load(&[code_seg(&halt()), data(GUARD - 1, 16)], CODE),
        Err(LoadError::SegmentOutOfRange { .. })
    ));
    // Ending exactly at the top is fine; one byte past is not.
    assert!(load(&[code_seg(&halt()), data(MEM - 16, 16)], CODE).is_ok());
    assert!(matches!(
        load(&[code_seg(&halt()), data(MEM - 15, 16)], CODE),
        Err(LoadError::SegmentOutOfRange { .. })
    ));
    // File bytes may fill the segment, never exceed it.
    let full = Seg {
        vaddr: 0x2_0000,
        data: vec![1; 32],
        mem_len: 32,
        flags: PF_R,
    };
    assert!(load(&[code_seg(&halt()), full], CODE).is_ok());
    let over = Seg {
        vaddr: 0x2_0000,
        data: vec![1; 33],
        mem_len: 32,
        flags: PF_R,
    };
    assert!(matches!(
        load(&[code_seg(&halt()), over], CODE),
        Err(LoadError::SegmentOutOfRange { .. })
    ));
}

#[test]
fn segments_may_touch_but_not_overlap() {
    let code = code_seg(&halt()); // [CODE, CODE + 8)
    let end = CODE + 8;
    let touching = Seg {
        vaddr: end,
        data: vec![],
        mem_len: 8,
        flags: PF_R | PF_W,
    };
    assert!(load(&[code_seg(&halt()), touching], CODE).is_ok());
    let overlapping = Seg {
        vaddr: end - 4,
        data: vec![],
        mem_len: 8,
        flags: PF_R | PF_W,
    };
    assert_eq!(
        load(&[code, overlapping], CODE).err(),
        Some(LoadError::OverlappingSegments { addr: end - 4 })
    );
    // Overlap from below too.
    let below = Seg {
        vaddr: CODE - 4,
        data: vec![],
        mem_len: 8,
        flags: PF_R | PF_W,
    };
    assert!(matches!(
        load(&[code_seg(&halt()), below], CODE),
        Err(LoadError::OverlappingSegments { .. })
    ));
}

#[test]
fn the_entry_must_be_a_whole_instruction_inside_code() {
    let code = || code_seg(&halt()); // 8 bytes: two instructions
    assert!(load(&[code()], CODE + 4).is_ok(), "the last instruction");
    assert!(matches!(
        load(&[code()], CODE + 8),
        Err(LoadError::BadEntry(_))
    ));
    assert!(matches!(
        load(&[code()], CODE - 4),
        Err(LoadError::BadEntry(_))
    ));
    assert!(matches!(
        load(&[code()], CODE + 2),
        Err(LoadError::BadEntry(_))
    ));
    // An entry in a data segment is refused.
    let data = Seg {
        vaddr: 0x2_0000,
        data: vec![0; 8],
        mem_len: 8,
        flags: PF_R,
    };
    assert!(matches!(
        load(&[code(), data], 0x2_0000),
        Err(LoadError::BadEntry(_))
    ));
}

#[test]
fn memory_access_is_exact_at_its_edges() {
    let data = Seg {
        vaddr: 0x2_0000,
        data: vec![9; 16],
        mem_len: 16,
        flags: PF_R,
    };
    let mut m = load(&[code_seg(&halt()), data], CODE).unwrap();
    let mem = m.memory_mut();
    // Read-only data: readable, not writable, at every edge.
    assert_eq!(mem.slice(0x2_0000, 16), Some(&[9u8; 16][..]));
    assert!(mem.write(0x2_0000 + 15, &[1]).is_none());
    assert!(
        mem.write(0x2_0000 - 1, &[1, 2]).is_none(),
        "straddles into it"
    );
    assert!(mem.write(0x2_0000 - 1, &[1]).is_some(), "just below it");
    assert!(mem.write(0x2_0000 + 16, &[1]).is_some(), "just above it");
    // The top of memory: the last byte, not one past it.
    assert!(mem.write(MEM - 1, &[1]).is_some());
    assert!(mem.write(MEM - 1, &[1, 2]).is_none());
    assert!(mem.slice(MEM - 1, 1).is_some());
    assert!(mem.slice(MEM - 1, 2).is_none());
    // The guard page: the first byte after it, not the last byte in it.
    assert!(mem.slice(GUARD, 1).is_some());
    assert!(mem.slice(GUARD - 1, 1).is_none());
}

/// A host that answers call 7 with two values and reports its gas.
struct Answer {
    seen_gas: u64,
}
impl Host for Answer {
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String> {
        match cx.call() {
            0 => Ok(Flow::Halt),
            7 => {
                self.seen_gas = cx.gas_left();
                cx.set_ret(0x1234);
                cx.set_ret2(0x5678);
                Ok(Flow::Continue)
            }
            _ => Err("no".into()),
        }
    }
}

#[test]
fn the_host_interface_reports_what_it_should() {
    let code = [
        addi(17, 0, 7), // a7 = 7
        ECALL,
        addi(5, 10, 0), // t0 = a0
        addi(6, 11, 0), // t1 = a1
        addi(17, 0, 0),
        ECALL,
    ];
    let mut m = Machine::from_words(&code, CODE, &Config::default()).unwrap();
    let mut host = Answer { seen_gas: 0 };
    let done = m.run(&mut host, 1_000).unwrap();
    assert_eq!(m.reg(5), 0x1234);
    assert_eq!(m.reg(6), 0x5678);
    assert!(
        host.seen_gas > 0 && host.seen_gas < 1_000,
        "{}",
        host.seen_gas
    );
    assert_eq!(m.gas_left(), 1_000 - done.gas_used);
    assert!(m.gas_left() > 1);
    // After a halt, pc is past the last ecall.
    assert_eq!(m.pc(), CODE + 4 * code.len() as u64);
}

#[test]
fn traps_say_where_they_happened() {
    // An illegal word as the third instruction.
    let code = [addi(5, 0, 1), addi(5, 0, 2), 0xffff_ffff];
    let mut m = Machine::from_words(&code, CODE, &Config::default()).unwrap();
    let trap = m.run(&mut Answer { seen_gas: 0 }, 1_000).unwrap_err();
    assert_eq!(trap.pc(), CODE + 8);
    assert!(matches!(trap, Trap::IllegalInstruction { .. }));
    assert_eq!(
        trap.to_string(),
        format!("illegal instruction 0xffffffff at {:#x}", CODE + 8)
    );
    // Running out of gas: the pc of the instruction that could not run, and
    // what was left that it could not cover.
    let mut m = Machine::from_words(&[addi(5, 0, 1); 8], CODE, &Config::default()).unwrap();
    let trap = m.run(&mut Answer { seen_gas: 0 }, 3).unwrap_err();
    assert!(matches!(trap, Trap::OutOfGas { .. }));
    assert!(trap.pc() > CODE);
    assert!(m.gas_left() < 3);
}

/// Charges exactly what is left, then halts.
struct SpendAll;
impl Host for SpendAll {
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String> {
        let left = cx.gas_left();
        cx.charge(left)?;
        Ok(Flow::Halt)
    }
}

#[test]
fn the_host_can_spend_exactly_what_is_left() {
    let mut m = Machine::from_words(&[ECALL], CODE, &Config::default()).unwrap();
    let done = m
        .run(&mut SpendAll, 500)
        .expect("spending all gas is allowed");
    assert_eq!(done.gas_used, 500);
    assert_eq!(m.gas_left(), 0);
}

#[test]
fn the_host_sees_the_gas_that_is_really_left() {
    let code = [addi(17, 0, 7), ECALL, addi(17, 0, 0), ECALL];
    let mut m = Machine::from_words(&code, CODE, &Config::default()).unwrap();
    let mut host = Answer { seen_gas: 0 };
    m.run(&mut host, 1_000).unwrap();
    // Only the instructions before it (and the ecall) have been paid for.
    assert!(
        host.seen_gas > 900 && host.seen_gas < 1_000,
        "{}",
        host.seen_gas
    );
}

#[test]
fn each_run_counts_only_its_own_instructions() {
    // Halt, then (resumed at the next word) three more and halt again.
    let code = [
        addi(17, 0, 0),
        ECALL,
        addi(5, 0, 1),
        addi(5, 0, 2),
        addi(17, 0, 0),
        ECALL,
    ];
    let mut m = Machine::from_words(&code, CODE, &Config::default()).unwrap();
    let first = m.run(&mut Answer { seen_gas: 0 }, 1_000).unwrap();
    assert_eq!(first.instructions, 2);
    let second = m.run(&mut Answer { seen_gas: 0 }, 1_000).unwrap();
    assert_eq!(second.instructions, 4);
}

#[test]
fn a_bare_64_byte_header_is_read_as_elf() {
    // Exactly a header and nothing else: an ELF with no segments, not "not
    // an ELF".
    let header = &elf(&[], CODE, 0, 56)[..64];
    assert_eq!(
        Machine::load(header, &Config::default()).err(),
        Some(LoadError::BadSegmentCount(0))
    );
    assert_eq!(
        Machine::load(&header[..63], &Config::default()).err(),
        Some(LoadError::NotElf)
    );
}

#[test]
fn load_errors_explain_themselves() {
    let messages = [
        LoadError::NotElf.to_string(),
        LoadError::UnsupportedFlags(1).to_string(),
        LoadError::BadEntry(0x10).to_string(),
        LoadError::OverlappingSegments { addr: 0x2000 }.to_string(),
    ];
    assert!(messages.iter().all(|m| !m.is_empty()));
    assert_eq!(messages[0], "not an ELF file");
    assert!(messages[2].contains("0x10"), "{}", messages[2]);
}
