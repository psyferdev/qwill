#!/usr/bin/env bash
# Builds the genesis runtime and the upgrade-test runtime, reproducibly.
set -euo pipefail
cd "$(dirname "$0")"
unset CARGO_TARGET_DIR RUSTFLAGS CARGO_ENCODED_RUSTFLAGS
out=../crates/chain/runtime
mkdir -p "$out" ../crates/chain/tests/fixtures
cargo build --release
cp target/riscv64im-unknown-none-elf/release/qwill-runtime "$out/qwill-runtime.elf"
cargo build --release --features upgrade-test --target-dir target/v2
cp target/v2/riscv64im-unknown-none-elf/release/qwill-runtime ../crates/chain/tests/fixtures/runtime-v2.elf
cargo build --release --features upgrade-test-broken --target-dir target/broken
cp target/broken/riscv64im-unknown-none-elf/release/qwill-runtime ../crates/chain/tests/fixtures/runtime-broken.elf
cargo build --release --features upgrade-test-v3 --target-dir target/v3
cp target/v3/riscv64im-unknown-none-elf/release/qwill-runtime ../crates/chain/tests/fixtures/runtime-v3.elf
cargo build --release --features upgrade-test-hog --target-dir target/hog
cp target/hog/riscv64im-unknown-none-elf/release/qwill-runtime ../crates/chain/tests/fixtures/runtime-hog.elf
ls -l "$out/qwill-runtime.elf" ../crates/chain/tests/fixtures/runtime-*.elf
