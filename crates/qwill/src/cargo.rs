//! `qwill test` and `qwill bench`: thin wrappers around cargo.
//!
//! Dev notes:
//! - Both pass cargo's exit code straight through, so CI can use them.
//! - Run them from anywhere inside the workspace; cargo finds the root itself.
//! - `CARGO` is set by cargo when it runs us (`cargo qwill ...`), which keeps
//!   us on the same toolchain. Otherwise we fall back to plain `cargo`.

use crate::Result;
use std::ffi::OsString;
use std::process::{Command, ExitCode};

/// `qwill test [FILTER...]`. Anything after `test` goes to `cargo test`, so
/// `qwill test votes` and `qwill test -- --nocapture` both work.
pub fn test(extra: &[String]) -> Result<ExitCode> {
    let mut args: Vec<&str> = vec!["test", "--release", "--workspace"];
    args.extend(extra.iter().map(String::as_str));
    run_cargo(&args)
}

/// `qwill bench [--blake3]`. The flag switches vote-key hashing from SHAKE256
/// to BLAKE3, which is faster but not the standard FIPS 205 choice.
pub fn bench(extra: &[String]) -> Result<ExitCode> {
    let mut args = vec!["run", "--release", "-p", "qwill-bench"];
    for flag in extra {
        match flag.as_str() {
            "--blake3" => args.extend(["--features", "blake3"]),
            other => return Err(format!("bench: unknown option `{other}`").into()),
        }
    }
    run_cargo(&args)
}

fn run_cargo(args: &[&str]) -> Result<ExitCode> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let status = Command::new(&cargo)
        .args(args)
        .status()
        .map_err(|e| format!("could not start {cargo:?}: {e}"))?;

    // `code()` is None only when the process was killed by a signal.
    Ok(match status.code() {
        Some(0) => ExitCode::SUCCESS,
        Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        None => ExitCode::FAILURE,
    })
}
