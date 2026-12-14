//! Decode and execute one RV64IM instruction.
//!
//! Follows the RISC-V Unprivileged ISA (RV64I base, M extension) exactly:
//! - `x0` always reads 0; writes to it are dropped.
//! - Results of 32-bit (`*W`) instructions are sign-extended to 64 bits.
//! - Division by zero gives all ones (quotient) or the dividend (remainder);
//!   `MIN / -1` gives `MIN` with remainder 0. No trap, as the spec says.
//!
//! Where the spec leaves a choice to the implementation we pick the strict one,
//! the same one zkVMs make: misaligned loads, stores and jump targets trap.

use crate::{Machine, Trap};

pub(crate) enum Step {
    /// The instruction ran; `pc` points at the next one.
    Next,
    /// An `ecall`: `pc` still points at it, the host handles it.
    Ecall,
}

#[inline]
fn rd(w: u32) -> usize {
    ((w >> 7) & 31) as usize
}
#[inline]
fn rs1(w: u32) -> usize {
    ((w >> 15) & 31) as usize
}
#[inline]
fn rs2(w: u32) -> usize {
    ((w >> 20) & 31) as usize
}
#[inline]
fn funct3(w: u32) -> u32 {
    (w >> 12) & 7
}
#[inline]
fn funct7(w: u32) -> u32 {
    w >> 25
}

/// I-type immediate, sign-extended.
#[inline]
fn imm_i(w: u32) -> u64 {
    ((w as i32) >> 20) as i64 as u64
}
/// S-type immediate, sign-extended.
#[inline]
fn imm_s(w: u32) -> u64 {
    ((((w as i32) >> 25) << 5) | ((w >> 7) & 0x1f) as i32) as i64 as u64
}
/// B-type immediate, sign-extended.
#[inline]
fn imm_b(w: u32) -> u64 {
    let v = (((w as i32) >> 31) << 12)
        | (((w >> 7) & 1) << 11) as i32
        | (((w >> 25) & 0x3f) << 5) as i32
        | (((w >> 8) & 0xf) << 1) as i32;
    v as i64 as u64
}
/// U-type immediate, sign-extended to 64 bits.
#[inline]
fn imm_u(w: u32) -> u64 {
    ((w & 0xffff_f000) as i32) as i64 as u64
}
/// J-type immediate, sign-extended.
#[inline]
fn imm_j(w: u32) -> u64 {
    let v = (((w as i32) >> 31) << 20)
        | (w & 0x000f_f000) as i32
        | (((w >> 20) & 1) << 11) as i32
        | (((w >> 21) & 0x3ff) << 1) as i32;
    v as i64 as u64
}

/// Sign-extend the low 32 bits.
#[inline]
fn sext32(v: u64) -> u64 {
    v as u32 as i32 as i64 as u64
}

fn div(a: u64, b: u64) -> u64 {
    if b == 0 {
        u64::MAX
    } else {
        (a as i64).wrapping_div(b as i64) as u64
    }
}
fn divu(a: u64, b: u64) -> u64 {
    a.checked_div(b).unwrap_or(u64::MAX)
}
fn rem(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        (a as i64).wrapping_rem(b as i64) as u64
    }
}
fn remu(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        a % b
    }
}
fn divw(a: u64, b: u64) -> u64 {
    let (a, b) = (a as i32, b as i32);
    if b == 0 {
        u64::MAX
    } else {
        a.wrapping_div(b) as i64 as u64
    }
}
fn divuw(a: u64, b: u64) -> u64 {
    match (a as u32).checked_div(b as u32) {
        Some(q) => q as i32 as i64 as u64,
        None => u64::MAX,
    }
}
fn remw(a: u64, b: u64) -> u64 {
    let (a, b) = (a as i32, b as i32);
    if b == 0 {
        a as i64 as u64
    } else {
        a.wrapping_rem(b) as i64 as u64
    }
}
fn remuw(a: u64, b: u64) -> u64 {
    let (a, b) = (a as u32, b as u32);
    if b == 0 {
        a as i32 as i64 as u64
    } else {
        (a % b) as i32 as i64 as u64
    }
}

/// Run the instruction at `m.pc`, charging gas first.
pub(crate) fn step(m: &mut Machine, gas_left: &mut u64) -> Result<Step, Trap> {
    let pc = m.pc;
    let w = m.mem.fetch(pc).ok_or(Trap::FetchFault { pc })?;
    let illegal = Trap::IllegalInstruction { pc, word: w };
    let c = m.costs;

    // Charge before running, so an out-of-gas instruction has no effect.
    macro_rules! charge {
        ($cost:expr) => {{
            let cost = $cost;
            if *gas_left < cost {
                return Err(Trap::OutOfGas { pc });
            }
            *gas_left -= cost;
        }};
    }

    let x = |i: usize| m.regs[i];
    let (a, b) = (x(rs1(w)), x(rs2(w)));
    let mut next = pc.wrapping_add(4);
    let mut result: Option<u64> = None;

    match w & 0x7f {
        // LUI
        0x37 => {
            charge!(c.alu);
            result = Some(imm_u(w));
        }
        // AUIPC
        0x17 => {
            charge!(c.alu);
            result = Some(pc.wrapping_add(imm_u(w)));
        }
        // JAL
        0x6f => {
            charge!(c.branch);
            let target = pc.wrapping_add(imm_j(w));
            if !target.is_multiple_of(4) {
                return Err(Trap::Misaligned { pc, addr: target });
            }
            result = Some(next);
            next = target;
        }
        // JALR
        0x67 => {
            if funct3(w) != 0 {
                return Err(illegal);
            }
            charge!(c.branch);
            let target = a.wrapping_add(imm_i(w)) & !1;
            if !target.is_multiple_of(4) {
                return Err(Trap::Misaligned { pc, addr: target });
            }
            result = Some(next);
            next = target;
        }
        // Branches
        0x63 => {
            let taken = match funct3(w) {
                0 => a == b,
                1 => a != b,
                4 => (a as i64) < (b as i64),
                5 => (a as i64) >= (b as i64),
                6 => a < b,
                7 => a >= b,
                _ => return Err(illegal),
            };
            charge!(c.branch);
            if taken {
                let target = pc.wrapping_add(imm_b(w));
                if !target.is_multiple_of(4) {
                    return Err(Trap::Misaligned { pc, addr: target });
                }
                next = target;
            }
        }
        // Loads
        0x03 => {
            let (n, signed) = match funct3(w) {
                0 => (1, true),
                1 => (2, true),
                2 => (4, true),
                3 => (8, false),
                4 => (1, false),
                5 => (2, false),
                6 => (4, false),
                _ => return Err(illegal),
            };
            charge!(c.memory);
            let addr = a.wrapping_add(imm_i(w));
            if addr % n != 0 {
                return Err(Trap::Misaligned { pc, addr });
            }
            let v = m.mem.load(addr, n).ok_or(Trap::LoadFault { pc, addr })?;
            let shift = 64 - 8 * n as u32;
            result = Some(if signed {
                (((v << shift) as i64) >> shift) as u64
            } else {
                v
            });
        }
        // Stores
        0x23 => {
            let n = match funct3(w) {
                0 => 1,
                1 => 2,
                2 => 4,
                3 => 8,
                _ => return Err(illegal),
            };
            charge!(c.memory);
            let addr = a.wrapping_add(imm_s(w));
            if addr % n != 0 {
                return Err(Trap::Misaligned { pc, addr });
            }
            m.mem
                .store(addr, n, b)
                .ok_or(Trap::StoreFault { pc, addr })?;
        }
        // OP-IMM
        0x13 => {
            let imm = imm_i(w);
            let shamt = (w >> 20) & 0x3f;
            let v = match funct3(w) {
                0 => a.wrapping_add(imm),
                1 if w >> 26 == 0 => a << shamt,
                2 => ((a as i64) < (imm as i64)) as u64,
                3 => (a < imm) as u64,
                4 => a ^ imm,
                5 if w >> 26 == 0 => a >> shamt,
                5 if w >> 26 == 0x10 => ((a as i64) >> shamt) as u64,
                6 => a | imm,
                7 => a & imm,
                _ => return Err(illegal),
            };
            charge!(c.alu);
            result = Some(v);
        }
        // OP-IMM-32
        0x1b => {
            let shamt = (w >> 20) & 0x1f;
            let v = match (funct3(w), funct7(w)) {
                (0, _) => sext32(a.wrapping_add(imm_i(w))),
                (1, 0) => sext32(((a as u32) << shamt) as u64),
                (5, 0) => sext32(((a as u32) >> shamt) as u64),
                (5, 0x20) => ((a as i32) >> shamt) as i64 as u64,
                _ => return Err(illegal),
            };
            charge!(c.alu);
            result = Some(v);
        }
        // OP
        0x33 => {
            let (v, cost) = match (funct7(w), funct3(w)) {
                (0x00, 0) => (a.wrapping_add(b), c.alu),
                (0x20, 0) => (a.wrapping_sub(b), c.alu),
                (0x00, 1) => (a << (b & 63), c.alu),
                (0x00, 2) => (((a as i64) < (b as i64)) as u64, c.alu),
                (0x00, 3) => ((a < b) as u64, c.alu),
                (0x00, 4) => (a ^ b, c.alu),
                (0x00, 5) => (a >> (b & 63), c.alu),
                (0x20, 5) => (((a as i64) >> (b & 63)) as u64, c.alu),
                (0x00, 6) => (a | b, c.alu),
                (0x00, 7) => (a & b, c.alu),
                (0x01, 0) => (a.wrapping_mul(b), c.mul),
                (0x01, 1) => (
                    (((a as i64 as i128) * (b as i64 as i128)) >> 64) as u64,
                    c.mul,
                ),
                (0x01, 2) => (
                    (((a as i64 as i128) * (b as u128 as i128)) >> 64) as u64,
                    c.mul,
                ),
                (0x01, 3) => ((((a as u128) * (b as u128)) >> 64) as u64, c.mul),
                (0x01, 4) => (div(a, b), c.div),
                (0x01, 5) => (divu(a, b), c.div),
                (0x01, 6) => (rem(a, b), c.div),
                (0x01, 7) => (remu(a, b), c.div),
                _ => return Err(illegal),
            };
            charge!(cost);
            result = Some(v);
        }
        // OP-32
        0x3b => {
            let (v, cost) = match (funct7(w), funct3(w)) {
                (0x00, 0) => (sext32(a.wrapping_add(b)), c.alu),
                (0x20, 0) => (sext32(a.wrapping_sub(b)), c.alu),
                (0x00, 1) => (sext32(((a as u32) << (b & 31)) as u64), c.alu),
                (0x00, 5) => (sext32(((a as u32) >> (b & 31)) as u64), c.alu),
                (0x20, 5) => (((a as i32) >> (b & 31)) as i64 as u64, c.alu),
                (0x01, 0) => (sext32(a.wrapping_mul(b)), c.mul),
                (0x01, 4) => (divw(a, b), c.div),
                (0x01, 5) => (divuw(a, b), c.div),
                (0x01, 6) => (remw(a, b), c.div),
                (0x01, 7) => (remuw(a, b), c.div),
                _ => return Err(illegal),
            };
            charge!(cost);
            result = Some(v);
        }
        // MISC-MEM: FENCE is a no-op on a single hart. FENCE.I (Zifencei) is not
        // part of RV64IM and code is never writable anyway.
        0x0f => {
            if funct3(w) != 0 {
                return Err(illegal);
            }
            charge!(c.alu);
        }
        // SYSTEM: only ECALL and EBREAK; there are no CSRs.
        0x73 => match w {
            0x0000_0073 => {
                charge!(c.ecall);
                m.instructions += 1;
                return Ok(Step::Ecall);
            }
            0x0010_0073 => return Err(Trap::Breakpoint { pc }),
            _ => return Err(illegal),
        },
        _ => return Err(illegal),
    }

    if let Some(v) = result {
        let d = rd(w);
        if d != 0 {
            m.regs[d] = v;
        }
    }
    m.pc = next;
    m.instructions += 1;
    Ok(Step::Next)
}
