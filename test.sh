#!/bin/bash
# Runs the programs in user/testbin/ in QEMU: all of them, or only the ones named.
#
# usage: test.sh [<test>...]
set -e

cargo build --release --package user

# shellcheck disable=SC2046
test_bins=$(find user/testbin/*.rs | sed 's|user/testbin/\(.*\)\.rs|target/riscv64gc-unknown-none-elf/release/_\1|')

# init.rs checks for this file to run testrunner instead of sh, and testrunner reads the names of
# the tests to run from it.
printf '%s\n' "$@" > /tmp/testmode

# Back up the original fs.img, if there is one, and restore it on exit.
if [ -f target/fs.img ]; then
  mv target/fs.img /tmp/fs.img.backup
  trap 'mv /tmp/fs.img.backup target/fs.img' EXIT
fi

qemu-img create target/fs.img 256M

# Pass test binaries and the testmode marker as extra files to mkfs.sh.
# shellcheck disable=SC2086
./mkfs.sh $test_bins /tmp/testmode

if ! cargo run --release; then
  echo "test failed"
  exit 1
fi

echo "test passed"
