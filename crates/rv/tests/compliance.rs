//! The official riscv-tests suites for RV64I (`rv64ui`) and M (`rv64um`),
//! written by the RISC-V authors, run through qwill-rv.
//!
//! The ELF files live in `compliance/elf` and are rebuilt with
//! `compliance/build.sh`. Each test ends with `ecall`: a0 = 0 is a pass,
//! anything else is the number of the failing test case.
//!
//! Two upstream tests are left out on purpose (see `build.sh`): `fence_i`
//! (Zifencei is not part of RV64IM) and `ma_data` (misaligned access, which
//! qwill-rv traps on by design).

use qwill_rv::{Config, Ctx, Flow, Host, Machine};
use std::path::Path;

struct Exit(Option<u64>);

impl Host for Exit {
    fn ecall(&mut self, cx: &mut Ctx<'_>) -> Result<Flow, String> {
        if cx.call() != 0 {
            return Err(format!("unexpected ecall {}", cx.call()));
        }
        self.0 = Some(cx.arg(0));
        Ok(Flow::Halt)
    }
}

#[test]
fn official_rv64ui_and_rv64um_suites_pass() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("compliance/elf");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("rv64u"))
        .collect();
    names.sort();
    assert!(
        names.len() >= 60,
        "expected the full suite, found {}",
        names.len()
    );

    let mut failures = Vec::new();
    for name in &names {
        let elf = std::fs::read(dir.join(name)).unwrap();
        let mut m = match Machine::load(&elf, &Config::default()) {
            Ok(m) => m,
            Err(e) => {
                failures.push(format!("{name}: load: {e}"));
                continue;
            }
        };
        let mut host = Exit(None);
        match m.run(&mut host, 10_000_000) {
            Ok(_) if host.0 == Some(0) => {}
            Ok(_) => failures.push(format!("{name}: failed test case {}", host.0.unwrap())),
            Err(trap) => failures.push(format!("{name}: trap: {trap}")),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} failed:\n{}",
        failures.len(),
        names.len(),
        failures.join("\n")
    );
    eprintln!("{} riscv-tests passed", names.len());
}
