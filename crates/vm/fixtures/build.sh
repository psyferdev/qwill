#!/usr/bin/env bash
# Rebuild the test contracts in ../tests/fixtures. Needs the pinned nightly
# toolchain (rust-toolchain.toml installs it). The outputs are committed.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="$here/../tests/fixtures"
mkdir -p "$out"
(cd "$here" && cargo build --release)
for bin in toolbox nothing revert7 echo forwarder counter; do
  cp "$here/target/riscv64im-unknown-none-elf/release/$bin" "$out/$bin.elf"
done
# The example contracts, built the way a developer would.
for guest in managed-token tip-jar; do
  dir="$here/../../../guests/$guest"
  (cd "$dir" && cargo build --release)
done
cp "$here/../../../guests/managed-token/target/riscv64im-unknown-none-elf/release/managed-token-guest" "$out/managed_token.elf"
cp "$here/../../../guests/tip-jar/target/riscv64im-unknown-none-elf/release/tip-jar" "$out/tip_jar.elf"
ls -l "$out"
