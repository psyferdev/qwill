//! Decides whether this build is a *guest* build (code that runs inside the
//! RISC-V VM) and sets `cfg(guest)` if so.
//!
//! A guest build swaps `Context` for a version whose every operation is an
//! `ecall` out to the VM host (see `src/guest.rs`). Contract code does not
//! change.
//!
//! Dev notes:
//! - Building for `riscv64im-unknown-none-elf` turns it on by itself.
//! - To type-check the guest side on your own machine without the target:
//!   `QWILL_GUEST=1 cargo check -p qwill-contracts --lib`
//! - A cfg flag rather than a Cargo feature, because features are additive and
//!   unify across a workspace; one crate asking for "guest" must never flip
//!   everyone else's native build.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(guest)");
    println!("cargo::rerun-if-env-changed=QWILL_GUEST");

    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let is_vm = arch == "riscv64" && os == "none";
    if is_vm || std::env::var_os("QWILL_GUEST").is_some() {
        println!("cargo::rustc-cfg=guest");
    }
}
