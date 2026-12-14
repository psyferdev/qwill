//! A real Rust program, built for riscv64im-unknown-none-elf by the pinned
//! toolchain (`tests/guest/build.sh`), must compute exactly what the same code
//! computes natively. Plus: the loader refuses every malformed variant of it.

use qwill_rv::{Config, Ctx, Flow, Host, LoadError, Machine, Trap};

// The guest code deliberately uses plain `%`: it is a workload, not style.
#[allow(clippy::manual_is_multiple_of)]
mod native {
    include!("guest/src/work.rs");
}

const GUEST: &[u8] = include_bytes!("guest/selftest.elf");

struct Io {
    input: Vec<u8>,
    output: Option<Vec<u8>>,
}

impl Host for Io {
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String> {
        match cx.call() {
            1 => {
                let n = self.input.len().min(cx.arg(1) as usize);
                cx.charge(n as u64)?;
                cx.write(cx.arg(0), &self.input[..n])?;
                cx.set_ret(n as u64);
                Ok(Flow::Continue)
            }
            2 => {
                self.output = Some(cx.read(cx.arg(0), cx.arg(1))?.to_vec());
                Ok(Flow::Halt)
            }
            n => Err(format!("unknown ecall {n}")),
        }
    }
}

fn run_guest(input: &[u8]) -> (Vec<u8>, u64) {
    let mut m = Machine::load(GUEST, &Config::default()).expect("selftest.elf loads");
    let mut io = Io {
        input: input.to_vec(),
        output: None,
    };
    let end = m
        .run(&mut io, 50_000_000)
        .unwrap_or_else(|t| panic!("trap: {t}"));
    (io.output.expect("guest returned output"), end.gas_used)
}

#[test]
fn compiled_rust_matches_native_rust() {
    let inputs: [&[u8]; 6] = [
        b"",
        b"qwill",
        b"post-quantum",
        &[0xff; 200],
        b"\x00\x01\x02\x03",
        &[7; 256],
    ];
    for input in inputs {
        let (got, _) = run_guest(input);
        let mut want = [0u8; 64];
        native::work(input, &mut want);
        assert_eq!(got, want, "input {input:?}");
    }
}

#[test]
fn the_same_input_always_costs_the_same_gas() {
    let (a, gas_a) = run_guest(b"determinism");
    let (b, gas_b) = run_guest(b"determinism");
    assert_eq!(a, b);
    assert_eq!(gas_a, gas_b);
    assert!(
        gas_a > 1000,
        "gas {gas_a} looks too small for this much work"
    );
}

#[test]
fn the_guest_runs_out_of_gas_cleanly() {
    let mut m = Machine::load(GUEST, &Config::default()).unwrap();
    let mut io = Io {
        input: b"x".to_vec(),
        output: None,
    };
    assert!(matches!(m.run(&mut io, 500), Err(Trap::OutOfGas { .. })));
    assert!(io.output.is_none());
}

// ---- the loader ---------------------------------------------------------------

/// Offset of the program header for the executable PT_LOAD segment.
fn code_phdr(elf: &[u8]) -> usize {
    let phoff = u64::from_le_bytes(elf[32..40].try_into().unwrap()) as usize;
    let phnum = u16::from_le_bytes(elf[56..58].try_into().unwrap()) as usize;
    (0..phnum)
        .map(|i| phoff + i * 56)
        .find(|&o| elf[o..o + 4] == [1, 0, 0, 0] && elf[o + 4] & 1 == 1)
        .expect("an executable segment")
}

fn load(elf: &[u8]) -> Result<Machine, LoadError> {
    Machine::load(elf, &Config::default())
}

#[test]
fn the_loader_refuses_malformed_programs() {
    let good = GUEST.to_vec();
    assert!(load(&good).is_ok());

    assert_eq!(
        load(b"not an elf at all, just some bytes that are long enough to look at............")
            .err(),
        Some(LoadError::NotElf)
    );
    assert_eq!(load(&good[..40]).err(), Some(LoadError::NotElf));

    let mut e = good.clone();
    e[18] = 62; // x86-64
    assert_eq!(load(&e).err(), Some(LoadError::WrongMachine));

    let mut e = good.clone();
    e[4] = 1; // 32-bit class
    assert_eq!(load(&e).err(), Some(LoadError::WrongMachine));

    let mut e = good.clone();
    e[16] = 3; // ET_DYN
    assert_eq!(load(&e).err(), Some(LoadError::NotExecutable));

    for flag in [0x1u8, 0x2, 0x4, 0x8] {
        let mut e = good.clone();
        e[48] |= flag; // RVC, float ABI, RVE
        assert!(
            matches!(load(&e), Err(LoadError::UnsupportedFlags(_))),
            "flag {flag:#x}"
        );
    }

    let mut e = good.clone();
    let ph = code_phdr(&e);
    e[ph + 4] |= 2; // make the code segment writable too
    assert!(matches!(load(&e), Err(LoadError::WritableCode { .. })));

    let mut e = good.clone();
    let ph = code_phdr(&e);
    e[ph + 16..ph + 24].copy_from_slice(&0x800u64.to_le_bytes()); // into the guard page
    assert!(matches!(load(&e), Err(LoadError::SegmentOutOfRange { .. })));

    let mut e = good.clone();
    let ph = code_phdr(&e);
    e[ph + 8..ph + 16].copy_from_slice(&u64::MAX.to_le_bytes()); // file offset past the end
    assert_eq!(load(&e).err(), Some(LoadError::Truncated));

    let mut e = good.clone();
    let ph = code_phdr(&e);
    e[ph + 40..ph + 48].copy_from_slice(&u64::MAX.to_le_bytes()); // absurd size
    assert!(matches!(load(&e), Err(LoadError::SegmentOutOfRange { .. })));

    let mut e = good.clone();
    e[24..32].copy_from_slice(&0x10000u64.to_le_bytes()); // entry in read-only data
    assert_eq!(load(&e).err(), Some(LoadError::BadEntry(0x10000)));

    let mut e = good.clone();
    let entry = u64::from_le_bytes(e[24..32].try_into().unwrap());
    e[24..32].copy_from_slice(&(entry + 2).to_le_bytes()); // misaligned entry
    assert_eq!(load(&e).err(), Some(LoadError::BadEntry(entry + 2)));

    let mut e = good.clone();
    e[32..40].copy_from_slice(&u64::MAX.to_le_bytes()); // program headers past the end
    assert_eq!(load(&e).err(), Some(LoadError::Truncated));

    // Memory too small to hold the program, or not a valid size.
    for size in [0x2000, 0x1000, 0x12345, 1 << 40] {
        let config = Config {
            memory_size: size,
            ..Config::default()
        };
        assert!(
            Machine::load(&good, &config).is_err(),
            "memory size {size:#x}"
        );
    }
}

#[test]
fn the_loader_never_panics_on_corrupted_bytes() {
    // Flip every byte of the headers, one at a time, through a few values: the
    // loader must return Ok or Err, never panic.
    let good = GUEST.to_vec();
    let header_end = 64 + 56 * u16::from_le_bytes(good[56..58].try_into().unwrap()) as usize;
    for i in 0..header_end.min(good.len()) {
        for v in [0x00, 0xff, 0x80, 0x7f, good[i] ^ 1] {
            let mut e = good.clone();
            e[i] = v;
            if let Ok(mut m) = load(&e) {
                // If it still loads, running it must not panic either.
                let mut io = Io {
                    input: b"x".to_vec(),
                    output: None,
                };
                let _ = m.run(&mut io, 100_000);
            }
        }
    }
}

#[test]
fn the_loader_never_panics_on_hostile_header_fields() {
    // Write extreme and random 64-bit values into every 2-, 4- and 8-byte
    // field position of the headers.
    let good = GUEST.to_vec();
    let header_end = 64 + 56 * u16::from_le_bytes(good[56..58].try_into().unwrap()) as usize;
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut values = vec![
        0u64,
        u64::MAX,
        u64::MAX - 7,
        i64::MAX as u64,
        1 << 32,
        0x1000,
        0x10000,
    ];
    for _ in 0..24 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        values.push(seed);
    }
    for width in [2usize, 4, 8] {
        for i in (0..header_end.saturating_sub(width)).step_by(2) {
            for &v in &values {
                let mut e = good.clone();
                e[i..i + width].copy_from_slice(&v.to_le_bytes()[..width]);
                if let Ok(mut m) = load(&e) {
                    let mut io = Io {
                        input: b"x".to_vec(),
                        output: None,
                    };
                    let _ = m.run(&mut io, 100_000);
                }
            }
        }
    }
}
