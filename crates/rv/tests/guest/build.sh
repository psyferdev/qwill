#!/usr/bin/env bash
# Rebuild selftest.elf (committed, so tests don't need the nightly toolchain).
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release -Zbuild-std=core -Zbuild-std-features=compiler-builtins-mem \
  --target riscv64im-unknown-none-elf
cp target/riscv64im-unknown-none-elf/release/qwill-rv-selftest selftest.elf
echo "selftest.elf: $(wc -c < selftest.elf) bytes"
