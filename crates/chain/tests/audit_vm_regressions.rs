//! Regression tests for the December 2026 security review (QW-14, QW-26), built
//! from the VM review's proof of concept.

//! Audit PoCs (review-vm). Hand-assembled RV64IM contracts run through the
//! real Registry + VM. Run with:
//!   cargo test --release -p qwill-chain --test audit_vm -- --nocapture --test-threads=1

use qwill_chain::Registry;
use qwill_contracts::Address;
use qwill_vm::Vm;
use std::time::Instant;

// ---- tiny assembler -------------------------------------------------------
fn i(imm: i32, rs1: u32, f3: u32, rd: u32, op: u32) -> u32 {
    (((imm as u32) & 0xfff) << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op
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
fn lui(imm20: u32, rd: u32) -> u32 {
    (imm20 << 12) | (rd << 7) | 0x37
}
fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
    i(imm, rs1, 0, rd, 0x13)
}
const ECALL: u32 = 0x73;
const S1: u32 = 9;
const A0: u32 = 10;
const A1: u32 = 11;
const A2: u32 = 12;
const A3: u32 = 13;
const A4: u32 = 14;
const A5: u32 = 15;
const A6: u32 = 16;
const A7: u32 = 17;

const CODE: u64 = 0x10000;
const DATA: u64 = 0x20000;

/// ELF64 with code at CODE (R+X) and, if non-empty, `data` at DATA (R).
fn elf(code: &[u32], data: &[u8]) -> Vec<u8> {
    let code_bytes: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
    let nseg: u16 = if data.is_empty() { 1 } else { 2 };
    let hdr = 64 + 56 * nseg as usize;
    let mut out = vec![0u8; hdr];
    out[..4].copy_from_slice(b"\x7fELF");
    out[4] = 2;
    out[5] = 1;
    out[6] = 1;
    out[16..18].copy_from_slice(&2u16.to_le_bytes());
    out[18..20].copy_from_slice(&243u16.to_le_bytes());
    out[20..24].copy_from_slice(&1u32.to_le_bytes());
    out[24..32].copy_from_slice(&CODE.to_le_bytes());
    out[32..40].copy_from_slice(&64u64.to_le_bytes());
    out[52..54].copy_from_slice(&64u16.to_le_bytes());
    out[54..56].copy_from_slice(&56u16.to_le_bytes());
    out[56..58].copy_from_slice(&nseg.to_le_bytes());
    let mut ph = |idx: usize, flags: u32, off: u64, vaddr: u64, len: u64| {
        let p = 64 + 56 * idx;
        out[p..p + 4].copy_from_slice(&1u32.to_le_bytes());
        out[p + 4..p + 8].copy_from_slice(&flags.to_le_bytes());
        out[p + 8..p + 16].copy_from_slice(&off.to_le_bytes());
        out[p + 16..p + 24].copy_from_slice(&vaddr.to_le_bytes());
        out[p + 24..p + 32].copy_from_slice(&vaddr.to_le_bytes());
        out[p + 32..p + 40].copy_from_slice(&len.to_le_bytes());
        out[p + 40..p + 48].copy_from_slice(&len.to_le_bytes());
    };
    ph(0, 5, hdr as u64, CODE, code_bytes.len() as u64);
    if !data.is_empty() {
        ph(
            1,
            4,
            (hdr + code_bytes.len()) as u64,
            DATA,
            data.len() as u64,
        );
    }
    out.extend_from_slice(&code_bytes);
    out.extend_from_slice(data);
    out
}

const ME: Address = Address([0xA1; 20]);
const BIG_GAS: u64 = 5_000_000; // MAX_TX_GAS

fn deploy(reg: &mut Registry, salt: u64, elf: &[u8]) -> Address {
    reg.deploy_program(&Vm::new(), ME, salt, elf, &[], 0, 100_000)
        .expect("deploys")
        .address
}

#[test]
fn qw14_return_read_pays_for_every_copy() {
    use qwill_chain::spaces_address;
    use qwill_contracts::Writer;
    let mut reg = Registry::with_built_ins().unwrap();
    let spaces = spaces_address();
    // One-time setup: a space with a ~120 KiB html file.
    let html = vec![b'x'; 120 * 1024];
    let create = Writer::new()
        .byte(1)
        .bytes(b"big")
        .bytes(&html)
        .bytes(b"")
        .bytes(b"")
        .finish();
    let made = reg.call(spaces, ME, 0, BIG_GAS, &create).unwrap();
    assert!(made.result.is_ok(), "{:?}", made.result);
    println!("setup: space created for {} gas (one time)", made.gas_used);

    let file = Writer::new().byte(10).number(1).byte(0).finish();
    let mut data = spaces.0.to_vec();
    data.resize(32, 0);
    data.extend_from_slice(&file);
    let n: u32 = 0x40000;
    let mut c = vec![addi(A7, 0, 3), ECALL];
    let beq_at = c.len();
    c.push(0);
    // CALL spaces FILE(1, html) once
    c.extend_from_slice(&[
        lui((DATA >> 12) as u32, A0),
        lui((DATA >> 12) as u32, A1),
        addi(A1, A1, 32),
        addi(A2, 0, file.len() as i32),
        addi(A3, 0, 0),
        addi(A4, 0, 0),
        addi(A5, 0, 0),
        addi(A6, 0, 0),
        addi(A7, 0, 16),
        ECALL,
    ]);
    c.push(lui(n >> 12, S1));
    let top = c.len();
    c.extend_from_slice(&[lui(0x100, A0), addi(A7, 0, 18), ECALL]); // RETURN_READ -> 0x100000
    c.push(addi(S1, S1, -1));
    let here = c.len();
    c.push(b(((top as i32) - (here as i32)) * 4, 0, S1, 1));
    let exit = c.len();
    c.extend_from_slice(&[addi(A0, 0, 0), addi(A7, 0, 0), ECALL]);
    c[beq_at] = b(((exit - beq_at) as i32) * 4, 0, A0, 0);
    let reader = deploy(&mut reg, 30, &elf(&c, &data));
    let t = Instant::now();
    let out = reg.call(reader, ME, 0, BIG_GAS, &[1]).unwrap();
    let dt = t.elapsed();
    // 262,144 copies of 120 KiB used to fit in one transaction for ~3.7M
    // gas (about 32 GB copied). Now each copy pays per 32 bytes, so the same
    // loop runs out of gas after a few hundred.
    assert_eq!(out.result, Err(qwill_contracts::Error::OutOfGas));
    let copies = out.gas_used / (qwill_contracts::gas::COPY_PER_WORD * (html.len() as u64 / 32));
    assert!(copies < 1_000, "{copies} copies fit");
    println!(
        "{copies} copies of 120 KiB before running out of gas ({:?})",
        dt
    );
}

#[test]
fn qw26_the_abi_section_scan_is_linear() {
    let exit0 = [addi(A0, 0, 0), addi(A7, 0, 0), ECALL];
    let mut f = elf(&exit0, &[]);
    let budget = qwill_vm::MAX_PROGRAM_LEN - f.len();
    let n = budget / 2; // name table
    let s = (budget - n - 8) / 64; // section headers
    let names_at = f.len();
    f.extend(std::iter::repeat_n(b'a', n - 1));
    f.push(0);
    while !f.len().is_multiple_of(8) {
        f.push(0);
    }
    let shoff = f.len();
    for _ in 0..s {
        let mut h = [0u8; 64];
        h[4..8].copy_from_slice(&1u32.to_le_bytes()); // PROGBITS, sh_name = 0
        h[24..32].copy_from_slice(&(names_at as u64).to_le_bytes());
        h[32..40].copy_from_slice(&(n as u64).to_le_bytes());
        f.extend_from_slice(&h);
    }
    f[40..48].copy_from_slice(&(shoff as u64).to_le_bytes());
    f[58..60].copy_from_slice(&64u16.to_le_bytes());
    f[60..62].copy_from_slice(&(s as u16).to_le_bytes());
    f[62..64].copy_from_slice(&0u16.to_le_bytes());
    assert!(f.len() <= qwill_vm::MAX_PROGRAM_LEN);
    assert!(Vm::new().load(&f).is_ok());
    let t = Instant::now();
    let abi = qwill_vm::abi_of(&f);
    let took = t.elapsed();
    println!(
        "abi_of on a {} byte ELF ({s} sections x {n} byte names): {took:?}",
        f.len()
    );
    assert!(abi.is_none());
    // It took 186 ms before (quadratic); now a few microseconds. The bound
    // is loose so slow CI machines pass, and checked in release builds only.
    #[cfg(not(debug_assertions))]
    assert!(took.as_millis() < 20, "{took:?}");
}
