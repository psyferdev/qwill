#!/usr/bin/env bash
# Rebuild the riscv-tests ELF files that `tests/compliance.rs` runs.
#
#   ./build.sh /path/to/riscv-tests
#
# Needs clang and ld.lld (any recent LLVM). The output is committed, so you
# only run this to update the suite.
set -euo pipefail
src="${1:?path to a riscv-tests checkout}"
here="$(cd "$(dirname "$0")" && pwd)"
out="$here/elf"
rm -rf "$out" && mkdir -p "$out"
# fence_i: Zifencei is not part of RV64IM. ma_data: misaligned access, which
# qwill-rv deliberately traps on.
skip=" fence_i ma_data "
for suite in rv64ui rv64um; do
  for f in "$src/isa/$suite"/*.S; do
    name="$(basename "$f" .S)"
    [[ "$skip" == *" $name "* ]] && continue
    clang --target=riscv64-unknown-elf -march=rv64im -mabi=lp64 -mno-relax \
      -nostdlib -static -fuse-ld=lld -Wl,--no-relax -Wl,-T,"$here/link.ld" \
      -I"$here/env" -I"$src/isa/macros/scalar" \
      -o "$out/$suite-$name" "$f"
  done
done
for e in "$out"/rv64*; do llvm-strip "$e"; done
cp "$src/LICENSE" "$out/LICENSE.riscv-tests"
ls "$out" | grep -c '^rv64' | xargs echo "built"
