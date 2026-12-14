# 0001: RV64IM execution, post-quantum proofs, no prover lock-in

Status: accepted (December 2026)

## Decision

1. **Execution is 64-bit RISC-V, base integer plus multiply/divide (RV64IM).**
   The runtime and every contract are ordinary ELF files built from Rust with
   `cargo`. Nothing else: no compressed instructions (C), no atomics (A), no
   floating point (F/D), no CSRs.
2. **We run it with our own interpreter, `qwill-rv`.** Pure Rust, no `unsafe`,
   deterministic, gas-metered, with W^X memory and a guard page at address 0.
   Host calls go through `ecall`.
3. **Proofs must be post-quantum end to end.** Any proof Qwill accepts must rest
   on hash functions or lattices only. Wrapping a STARK in Groth16/PLONK over an
   elliptic curve (the default "final wrap" of several zkVMs) is not allowed.
4. **No prover is part of consensus.** Blocks commit to everything a prover
   needs (runtime hash, inputs, state roots), so provers can be swapped without
   a fork.
5. **Reference prover: SP1 Hypercube in STARK-only mode.** It scored highest
   when safety (post-quantum strength and maturity) is weighted heaviest.
   Magnetar and Lattice Jolt are tracked as upgrade candidates.

## Why RISC-V over Wasm

- RISC-V is a frozen, tiny, public ISA. An RV64IM interpreter fits in one file
  that a reviewer can read in an afternoon.
- Every serious zkVM proves RISC-V; Ethereum's L1 zkVM effort settled on
  64-bit RISC-V. Building on it today keeps the proving path open tomorrow.
- Any language with an LLVM backend compiles to it.

## Why our own interpreter

| Option | Why not (for now) |
|---|---|
| CKB-VM | Production-proven, but its production-consistent mode is assembly; the pure-Rust mode is for development. |
| PolkaVM | A modified RISC-V, still maturing. |
| Athena | A prototype tied to Spacemesh. |
| Miden, Cairo/Stwo | Post-quantum and strong, but custom instruction sets, not RISC-V. |

`qwill-rv` sits behind a small interface (`Machine`, `Host`), so a faster
engine can replace it later without touching contracts or the runtime.

## Toolchain

Stable Rust ships `riscv64im-unknown-none-elf` without a prebuilt core library
(tier 3). Qwill pins a nightly toolchain and builds `core`/`alloc` from source
(`-Zbuild-std`). `qwill build` does this for you; you never type the flags.
The interpreter refuses ELF files that ask for compressed instructions or a
floating-point ABI.

## Weighted scoring (safety first)

Weights: post-quantum strength 35, maturity and audits 35, RV64 fit 20,
proof size / speed / license 10.

| Prover | Score | Notes |
|---|---|---|
| SP1 Hypercube, STARK only | ~90 | Production; hash-based core; never use its Groth16 wrap. |
| Magnetar | ~69 | Hash-only and fastest, but a research preprint (2026). |
| Lattice Jolt | ~67 | Smallest post-quantum proofs, lattice-based, still alpha. |

Re-score when Magnetar ships audited code or Jolt leaves alpha.
