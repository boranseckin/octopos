#!/bin/bash
# Runs the programs in user/testbin/ in QEMU: all of them, or only the ones named.
#
# usage: test.sh [<test>...]
set -e
cd "$(dirname "$0")/.."

# A separate image, so that testing leaves the one used by `cargo run` alone.
image=target/test.img
release=target/riscv64gc-unknown-none-elf/release

cargo build --release

test_bins=()
for source in user/testbin/*.rs; do
  test_bins+=("$release/_$(basename "$source" .rs)")
done

# init.rs checks for this file to run testrunner instead of sh, and testrunner reads the names of
# the tests to run from it. mkfs keeps the file name, so it must be `testmode`.
printf '%s\n' "$@" > target/testmode

# Tests leave files behind, so always start from a new image.
rm -f "$image"
scripts/mkfs.sh "$image" "${test_bins[@]}" target/testmode

# The tests don't depend on the host's network, so use the backend that needs no
# setup, even if octopos0 exists.
if ! OCTOPOS_NET=${OCTOPOS_NET:-user} scripts/qemu.sh "$image" "$release/octopos"; then
  echo "test failed"
  exit 1
fi

echo "test passed"
