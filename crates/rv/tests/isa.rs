//! Instruction-level tests: hand-encoded programs, checked against the RISC-V
//! spec (and against Rust's i128/u128 arithmetic where that's the reference).

use qwill_rv::{Config, Costs, Ctx, Flow, Host, Machine, Trap};

// ---- a tiny assembler -------------------------------------------------------

fn r(f7: u32, rs2: u32, rs1: u32, f3: u32, rd: u32, op: u32) -> u32 {
    (f7 << 25) | (rs2 << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op
}
fn i(imm: i32, rs1: u32, f3: u32, rd: u32, op: u32) -> u32 {
    (((imm as u32) & 0xfff) << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op
}
fn s(imm: i32, rs2: u32, rs1: u32, f3: u32) -> u32 {
    let imm = imm as u32;
    (((imm >> 5) & 0x7f) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (f3 << 12)
        | ((imm & 0x1f) << 7)
        | 0x23
}
fn b(imm: i32, rs2: u32, rs1: u32, f3: u32) -> u32 {
    let imm = imm as u32;
    (((imm >> 12) & 1) << 31)
        | (((imm >> 5) & 0x3f) << 25)
        | (rs2 << 20)
        | (rs1 << 15)
        | (f3 << 12)
        | (((imm >> 1) & 0xf) << 8)
        | (((imm >> 11) & 1) << 7)
        | 0x63
}
fn jal(imm: i32, rd: u32) -> u32 {
    let imm = imm as u32;
    (((imm >> 20) & 1) << 31)
        | (((imm >> 1) & 0x3ff) << 21)
        | (((imm >> 11) & 1) << 20)
        | (((imm >> 12) & 0xff) << 12)
        | (rd << 7)
        | 0x6f
}
fn lui(imm20: u32, rd: u32) -> u32 {
    (imm20 << 12) | (rd << 7) | 0x37
}
fn auipc(imm20: u32, rd: u32) -> u32 {
    (imm20 << 12) | (rd << 7) | 0x17
}
fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    i(imm, rs1, 0, rd, 0x13)
}
fn jalr(rd: u32, rs1: u32, imm: i32) -> u32 {
    i(imm, rs1, 0, rd, 0x67)
}
const ECALL: u32 = 0x0000_0073;
const EBREAK: u32 = 0x0010_0073;

// Registers by number.
const A0: u32 = 10;
const A1: u32 = 11;
const A2: u32 = 12;
const T0: u32 = 5;
const T1: u32 = 6;
const SP: u32 = 2;

const CODE: u64 = 0x1_0000;

// ---- a host that halts on ecall 0 -------------------------------------------

#[derive(Default)]
struct Halter {
    calls: Vec<(u64, u64)>,
}
impl Host for Halter {
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String> {
        self.calls.push((cx.call(), cx.arg(0)));
        match cx.call() {
            0 => Ok(Flow::Halt),
            1 => Ok(Flow::Continue),
            2 => {
                cx.charge(cx.arg(0))?;
                Ok(Flow::Continue)
            }
            3 => Err("nope".into()),
            4 => {
                // write 8 bytes at a0, return the 8 bytes at a1
                let v = u64::from_le_bytes(cx.read(cx.arg(1), 8)?.try_into().unwrap());
                cx.write(cx.arg(0), &0xdead_beef_u64.to_le_bytes())?;
                cx.set_ret(v);
                Ok(Flow::Continue)
            }
            n => Err(format!("unknown call {n}")),
        }
    }
}

fn halt() -> [u32; 2] {
    [addi(17, 0, 0), ECALL] // a7 = 0; ecall
}

fn machine(code: &[u32]) -> Machine {
    Machine::from_words(code, CODE, &Config::default()).unwrap()
}

/// Run `code` followed by a halt, return the machine.
fn run(code: &[u32]) -> Machine {
    let mut all = code.to_vec();
    all.extend_from_slice(&halt());
    let mut m = machine(&all);
    m.run(&mut Halter::default(), 1_000_000)
        .unwrap_or_else(|t| panic!("trap: {t}"));
    m
}

/// Run one R-type op on (x, y) and return rd.
fn op(f7: u32, f3: u32, opcode: u32, x: u64, y: u64) -> u64 {
    let mut m = machine(&[r(f7, A1, A0, f3, A2, opcode), addi(17, 0, 0), ECALL]);
    m.set_reg(A0 as usize, x);
    m.set_reg(A1 as usize, y);
    m.run(&mut Halter::default(), 1000).unwrap();
    m.reg(A2 as usize)
}

/// A small deterministic PRNG so the property tests are reproducible.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let x = self.0;
        // Mix in edge cases often: they are where implementations go wrong.
        match x >> 60 {
            0 => 0,
            1 => u64::MAX,
            2 => i64::MIN as u64,
            3 => i64::MAX as u64,
            4 => 1,
            5 => (x as u32) as u64,
            6 => x as i32 as i64 as u64,
            _ => x.rotate_left(17) ^ (x >> 7),
        }
    }
}

// ---- tests ------------------------------------------------------------------

#[test]
fn x0_stays_zero() {
    let m = run(&[addi(0, 0, 5), lui(0x12345, 0)]);
    assert_eq!(m.reg(0), 0);
}

#[test]
fn lui_and_auipc_sign_extend() {
    let m = run(&[lui(0x80000, A0), lui(0x7ffff, A1), auipc(0xfffff, A2)]);
    assert_eq!(m.reg(10), 0xffff_ffff_8000_0000);
    assert_eq!(m.reg(11), 0x7fff_f000);
    assert_eq!(m.reg(12), (CODE + 8).wrapping_add(0xffff_ffff_ffff_f000));
}

#[test]
fn immediates_sign_extend() {
    let m = run(&[addi(A0, 0, -1), addi(A1, 0, 2047), addi(A2, 0, -2048)]);
    assert_eq!(m.reg(10), u64::MAX);
    assert_eq!(m.reg(11), 2047);
    assert_eq!(m.reg(12), (-2048i64) as u64);
}

#[test]
fn base_alu_matches_reference() {
    let mut g = Lcg(1);
    for _ in 0..2000 {
        let (x, y) = (g.next(), g.next());
        let sh = (y & 63) as u32;
        assert_eq!(op(0, 0, 0x33, x, y), x.wrapping_add(y), "add");
        assert_eq!(op(0x20, 0, 0x33, x, y), x.wrapping_sub(y), "sub");
        assert_eq!(op(0, 1, 0x33, x, y), x << sh, "sll");
        assert_eq!(
            op(0, 2, 0x33, x, y),
            ((x as i64) < (y as i64)) as u64,
            "slt"
        );
        assert_eq!(op(0, 3, 0x33, x, y), (x < y) as u64, "sltu");
        assert_eq!(op(0, 4, 0x33, x, y), x ^ y, "xor");
        assert_eq!(op(0, 5, 0x33, x, y), x >> sh, "srl");
        assert_eq!(op(0x20, 5, 0x33, x, y), ((x as i64) >> sh) as u64, "sra");
        assert_eq!(op(0, 6, 0x33, x, y), x | y, "or");
        assert_eq!(op(0, 7, 0x33, x, y), x & y, "and");
    }
}

#[test]
fn word_ops_sign_extend_32_bit_results() {
    let mut g = Lcg(2);
    let sx = |v: u32| v as i32 as i64 as u64;
    for _ in 0..2000 {
        let (x, y) = (g.next(), g.next());
        let (x32, y32) = (x as u32, y as u32);
        let sh = y32 & 31;
        assert_eq!(op(0, 0, 0x3b, x, y), sx(x32.wrapping_add(y32)), "addw");
        assert_eq!(op(0x20, 0, 0x3b, x, y), sx(x32.wrapping_sub(y32)), "subw");
        assert_eq!(op(0, 1, 0x3b, x, y), sx(x32 << sh), "sllw");
        assert_eq!(op(0, 5, 0x3b, x, y), sx(x32 >> sh), "srlw");
        assert_eq!(
            op(0x20, 5, 0x3b, x, y),
            sx(((x32 as i32) >> sh) as u32),
            "sraw"
        );
        assert_eq!(op(1, 0, 0x3b, x, y), sx(x32.wrapping_mul(y32)), "mulw");
    }
}

#[test]
fn multiply_high_matches_128_bit_reference() {
    let mut g = Lcg(3);
    for _ in 0..2000 {
        let (x, y) = (g.next(), g.next());
        assert_eq!(op(1, 0, 0x33, x, y), x.wrapping_mul(y), "mul");
        assert_eq!(
            op(1, 1, 0x33, x, y),
            (((x as i64 as i128) * (y as i64 as i128)) >> 64) as u64,
            "mulh"
        );
        assert_eq!(
            op(1, 2, 0x33, x, y),
            (((x as i64 as i128) * (y as i128)) >> 64) as u64,
            "mulhsu"
        );
        assert_eq!(
            op(1, 3, 0x33, x, y),
            (((x as u128) * (y as u128)) >> 64) as u64,
            "mulhu"
        );
    }
}

#[test]
fn division_edge_cases_follow_the_spec() {
    let min = i64::MIN as u64;
    let neg1 = u64::MAX;
    // div, divu, rem, remu by zero
    assert_eq!(op(1, 4, 0x33, 7, 0), neg1);
    assert_eq!(op(1, 5, 0x33, 7, 0), u64::MAX);
    assert_eq!(op(1, 6, 0x33, 7, 0), 7);
    assert_eq!(op(1, 7, 0x33, 7, 0), 7);
    // signed overflow
    assert_eq!(op(1, 4, 0x33, min, neg1), min);
    assert_eq!(op(1, 6, 0x33, min, neg1), 0);
    // rounding toward zero, remainder takes the dividend's sign
    assert_eq!(op(1, 4, 0x33, (-7i64) as u64, 2), (-3i64) as u64);
    assert_eq!(op(1, 6, 0x33, (-7i64) as u64, 2), (-1i64) as u64);
    // 32-bit versions
    let wmin = i32::MIN as i64 as u64;
    assert_eq!(op(1, 4, 0x3b, 7, 0), neg1, "divw /0");
    assert_eq!(op(1, 5, 0x3b, 7, 0), neg1, "divuw /0");
    assert_eq!(
        op(1, 6, 0x3b, 0xffff_ffff_8000_0005, 0),
        (0x8000_0005u32 as i32) as i64 as u64,
        "remw /0"
    );
    assert_eq!(
        op(1, 7, 0x3b, 0x1_8000_0005, 0),
        (0x8000_0005u32 as i32) as i64 as u64,
        "remuw /0"
    );
    assert_eq!(op(1, 4, 0x3b, wmin, neg1), wmin, "divw overflow");
    assert_eq!(op(1, 6, 0x3b, wmin, neg1), 0, "remw overflow");
    assert_eq!(
        op(1, 5, 0x3b, 0xffff_fffe, 1),
        u64::MAX - 1,
        "divuw sign-extends"
    );

    let mut g = Lcg(4);
    for _ in 0..2000 {
        let (x, y) = (g.next(), g.next());
        if y != 0 && !(x == min && y == neg1) {
            assert_eq!(op(1, 4, 0x33, x, y), ((x as i64) / (y as i64)) as u64);
            assert_eq!(op(1, 6, 0x33, x, y), ((x as i64) % (y as i64)) as u64);
        }
        if y != 0 {
            assert_eq!(op(1, 5, 0x33, x, y), x / y);
            assert_eq!(op(1, 7, 0x33, x, y), x % y);
        }
    }
}

#[test]
fn immediate_shifts_and_compares() {
    let m = run(&[
        addi(A0, 0, -16),
        i(4, A0, 5, A1, 0x13),         // srli a1, a0, 4
        i(0x400 | 4, A0, 5, A2, 0x13), // srai a2, a0, 4
        i(63, A0, 1, T0, 0x13),        // slli t0, a0, 63
        i(-1, 0, 3, T1, 0x13),         // sltiu t1, x0, -1  (0 < MAX)
        i(31, A0, 1, 7, 0x1b),         // slliw t2, a0, 31
    ]);
    assert_eq!(m.reg(11), (-16i64 as u64) >> 4);
    assert_eq!(m.reg(12), (-1i64) as u64);
    assert_eq!(m.reg(5), 0);
    assert_eq!(m.reg(6), 1);
    assert_eq!(m.reg(7), 0); // -16 << 31 has low 32 bits zero
}

#[test]
fn branches_and_jumps() {
    // a0 = 0; loop 10 times adding 3; then jal over a trap, jalr back.
    let code = [
        addi(A0, 0, 0),   // 0
        addi(T0, 0, 10),  // 4
        addi(A0, A0, 3),  // 8   loop:
        addi(T0, T0, -1), // 12
        b(-8, 0, T0, 1),  // 16  bne t0, x0, loop
        jal(8, 1),        // 20  jal ra, +8  -> 28
        EBREAK,           // 24  (skipped)
        addi(A1, 1, 0),   // 28  a1 = ra (= 24)
    ];
    let m = run(&code);
    assert_eq!(m.reg(10), 30);
    assert_eq!(m.reg(11), CODE + 24);
}

#[test]
fn signed_and_unsigned_branches() {
    // a0 = -1, a1 = 1. blt a0,a1 taken; bltu a0,a1 not taken.
    let code = [
        addi(A0, 0, -1),
        addi(A1, 0, 1),
        addi(A2, 0, 0),
        b(8, A1, A0, 4), // blt -> skip next
        addi(A2, A2, 1),
        b(8, A1, A0, 6), // bltu (MAX < 1 false) -> fall through
        addi(A2, A2, 10),
    ];
    assert_eq!(run(&code).reg(12), 10);
}

#[test]
fn loads_extend_and_stores_truncate() {
    let code = [
        addi(T0, SP, -64),     // t0 = scratch on the stack
        lui(0x89abd, A0),      // a0 = 0xffff_ffff_89ab_d000
        addi(A0, A0, -0x211),  // a0 = ...89ab_cdef
        s(0, A0, T0, 3),       // sd a0, 0(t0)
        i(0, T0, 0, A1, 0x03), // lb a1
        i(0, T0, 4, A2, 0x03), // lbu a2
        i(2, T0, 1, 28, 0x03), // lh t3, 2(t0)
        i(0, T0, 2, 29, 0x03), // lw t4
        i(0, T0, 6, 30, 0x03), // lwu t5
        s(8, A0, T0, 0),       // sb a0, 8(t0)
        i(8, T0, 3, 31, 0x03), // ld t6, 8(t0)
    ];
    let m = run(&code);
    assert_eq!(m.reg(10), 0xffff_ffff_89ab_cdef);
    assert_eq!(m.reg(11), 0xffff_ffff_ffff_ffef);
    assert_eq!(m.reg(12), 0xef);
    assert_eq!(m.reg(28), 0xffff_ffff_ffff_89ab);
    assert_eq!(m.reg(29), 0xffff_ffff_89ab_cdef);
    assert_eq!(m.reg(30), 0x89ab_cdef);
    assert_eq!(m.reg(31), 0xef);
}

#[test]
fn gas_is_charged_per_instruction_and_stops_before_running() {
    // 3 ALU (1 each) + addi a7 (1) + ecall (10) = 14
    let mut m = machine(&[
        addi(A0, 0, 1),
        addi(A0, A0, 1),
        addi(A0, A0, 1),
        addi(17, 0, 0),
        ECALL,
    ]);
    let end = m.run(&mut Halter::default(), 14).unwrap();
    assert_eq!(end.gas_used, 14);
    assert_eq!(end.instructions, 5);

    let mut m = machine(&[
        addi(A0, 0, 1),
        addi(A0, A0, 1),
        addi(A0, A0, 1),
        addi(17, 0, 0),
        ECALL,
    ]);
    assert_eq!(
        m.run(&mut Halter::default(), 2),
        Err(Trap::OutOfGas { pc: CODE + 8 })
    );
    assert_eq!(m.reg(10), 2, "the third add never ran");

    // Costs are configurable.
    let config = Config {
        costs: Costs {
            alu: 5,
            ..Costs::default()
        },
        ..Config::default()
    };
    let mut m =
        Machine::from_words(&[addi(A0, 0, 1), addi(17, 0, 0), ECALL], CODE, &config).unwrap();
    assert_eq!(m.run(&mut Halter::default(), 1000).unwrap().gas_used, 20);
}

#[test]
fn an_infinite_loop_runs_out_of_gas() {
    let mut m = machine(&[jal(0, 0)]);
    assert!(matches!(
        m.run(&mut Halter::default(), 10_000),
        Err(Trap::OutOfGas { .. })
    ));
}

#[test]
fn host_charges_and_errors() {
    // ecall 2 charges a0 gas.
    let mut m = machine(&[
        addi(A0, 0, 100),
        addi(17, 0, 2),
        ECALL,
        addi(17, 0, 0),
        ECALL,
    ]);
    let end = m.run(&mut Halter::default(), 1000).unwrap();
    assert_eq!(end.gas_used, 1 + 1 + 10 + 100 + 1 + 10);
    let mut m = machine(&[addi(A0, 0, 100), addi(17, 0, 2), ECALL]);
    assert_eq!(
        m.run(&mut Halter::default(), 50),
        Err(Trap::OutOfGas { pc: CODE + 8 })
    );
    // ecall 3 fails.
    let mut m = machine(&[addi(17, 0, 3), ECALL]);
    assert_eq!(
        m.run(&mut Halter::default(), 50),
        Err(Trap::Host {
            pc: CODE + 4,
            message: "nope".into()
        })
    );
}

#[test]
fn host_reads_and_writes_memory_with_the_same_rules() {
    let code = [
        addi(A0, SP, -16),
        addi(A1, SP, -8),
        addi(T0, 0, 42),
        s(-8, T0, SP, 3), // sd t0, -8(sp)
        addi(17, 0, 4),
        ECALL, // writes 0xdeadbeef at a0, returns 42
        addi(A1, A0, 0),
        i(-16, SP, 3, A2, 0x03),
        addi(17, 0, 0),
        ECALL,
    ];
    let mut m = machine(&code);
    m.run(&mut Halter::default(), 1000).unwrap();
    assert_eq!(m.reg(11), 42);
    assert_eq!(m.reg(12), 0xdead_beef);

    // The host may not write into code.
    let mut m = machine(&[lui(0x10, A0), addi(A1, SP, -8), addi(17, 0, 4), ECALL]);
    assert!(matches!(
        m.run(&mut Halter::default(), 1000),
        Err(Trap::Host { .. })
    ));
}

#[test]
fn memory_is_contained() {
    // Load from the guard page.
    let mut m = machine(&[i(8, 0, 3, A0, 0x03)]);
    assert_eq!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::LoadFault { pc: CODE, addr: 8 })
    );
    // Load past the end of memory.
    let mut m = machine(&[i(0, SP, 3, A0, 0x03)]);
    let top = Config::default().memory_size;
    assert_eq!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::LoadFault {
            pc: CODE,
            addr: top
        })
    );
    // Store into code (W^X).
    let mut m = machine(&[lui(0x10, A0), s(0, 0, A0, 2)]);
    assert_eq!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::StoreFault {
            pc: CODE + 4,
            addr: CODE
        })
    );
    // Jump into data (W^X).
    let mut m = machine(&[addi(A0, SP, -64), jalr(0, A0, 0)]);
    let target = (top & !15) - 64;
    assert_eq!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::FetchFault { pc: target })
    );
    // Address arithmetic that wraps around is still a fault.
    let mut m = machine(&[addi(A0, 0, -1), i(-7, A0, 3, A1, 0x03)]);
    assert!(matches!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::LoadFault { .. })
    ));
}

#[test]
fn misaligned_accesses_and_jumps_trap() {
    let mut m = machine(&[addi(A0, SP, -63), i(0, A0, 2, A1, 0x03)]);
    assert!(matches!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::Misaligned { .. })
    ));
    let mut m = machine(&[addi(A0, SP, -62), s(0, 0, A0, 3)]);
    assert!(matches!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::Misaligned { .. })
    ));
    let mut m = machine(&[jal(6, 0)]);
    assert!(matches!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::Misaligned { .. })
    ));
    let mut m = machine(&[lui(0x10, A0), jalr(0, A0, 2)]);
    assert!(matches!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::Misaligned { .. })
    ));
}

#[test]
fn everything_outside_rv64im_is_illegal() {
    let illegal = [
        0x0000_0000u32,                // all zeros (defined illegal)
        0xffff_ffff,                   // all ones
        0x4501_0001,                   // a compressed pair (c.nop + c.li)
        0xc000_2573,                   // csrr a0, cycle
        0x3020_0073,                   // mret
        0x1050_0073,                   // wfi
        0x0000_100f,                   // fence.i
        0x1005_252f,                   // lr.w (A extension)
        0x0005_2007,                   // flw (F extension)
        0x02b5_0553,                   // fadd.s
        r(0x02, A1, A0, 0, A2, 0x33),  // unknown funct7
        i(0x400 | 1, A0, 1, A1, 0x13), // slli with bad funct6
    ];
    for word in illegal {
        let mut m = machine(&[word]);
        assert_eq!(
            m.run(&mut Halter::default(), 100),
            Err(Trap::IllegalInstruction { pc: CODE, word }),
            "{word:#010x} should be illegal"
        );
    }
    let mut m = machine(&[EBREAK]);
    assert_eq!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::Breakpoint { pc: CODE })
    );
}

#[test]
fn fence_is_a_no_op() {
    let m = run(&[0x0ff0_000f, addi(A0, 0, 7)]);
    assert_eq!(m.reg(10), 7);
}

#[test]
fn running_off_the_end_of_code_is_a_fetch_fault() {
    let mut m = machine(&[addi(A0, 0, 1)]);
    assert_eq!(
        m.run(&mut Halter::default(), 100),
        Err(Trap::FetchFault { pc: CODE + 4 })
    );
}

#[test]
fn the_stack_guard_turns_overflow_into_a_fault() {
    let stack = 64 * 1024;
    let config = Config {
        stack_size: Some(stack),
        ..Config::default()
    };
    // Push forever: addi sp, sp, -16; sd ra, 0(sp); jump back.
    let code = [addi(SP, SP, -16), s(0, 1, SP, 3), jal(-8, 0)];
    let mut m = Machine::from_words(&code, CODE, &config).unwrap();
    let guard_end = config.memory_size - stack;
    match m.run(&mut Halter::default(), 10_000_000) {
        Err(Trap::StoreFault { addr, .. }) => {
            assert_eq!(
                addr,
                guard_end - 16,
                "the first store below the stack faults"
            )
        }
        other => panic!("expected a fault at the guard, got {other:?}"),
    }
    // Every 16 bytes of the stack above the guard were written on the way down.
    assert_eq!(m.reg(SP as usize), guard_end - 16);
}

#[test]
fn a_bad_stack_size_is_refused() {
    for stack in [100, 4 << 20, 8 << 20, (4 << 20) - 4096] {
        let config = Config {
            stack_size: Some(stack),
            ..Config::default()
        };
        assert!(
            Machine::from_words(&[EBREAK], CODE, &config).is_err(),
            "stack {stack}"
        );
    }
    // Code may not sit in the guard page.
    let config = Config {
        stack_size: Some(64 * 1024),
        ..Config::default()
    };
    let guard = config.memory_size - 64 * 1024 - 4096;
    assert!(Machine::from_words(&[EBREAK], guard, &config).is_err());
    assert!(Machine::from_words(&[EBREAK], guard - 4096, &config).is_ok());
}

#[test]
fn a_host_may_read_or_write_zero_bytes_at_any_address() {
    // Rust passes a dangling pointer (often 1) for an empty slice.
    // ecall 4 reads 8 bytes at a1 and writes 8 at a0, so use the memory API
    // directly through a tiny host instead.
    struct Empty;
    impl Host for Empty {
        fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String> {
            assert_eq!(cx.read(1, 0)?, &[] as &[u8]);
            cx.write(1, &[])?;
            cx.write(CODE, &[])?; // even "into code": nothing is written
            assert!(
                cx.read(1, 1).is_err(),
                "one byte at the guard page still faults"
            );
            Ok(Flow::Halt)
        }
    }
    let mut m = machine(&[ECALL]);
    m.run(&mut Empty, 100).unwrap();
}
