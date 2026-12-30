#!/bin/bash
# The cargo runner (see .cargo/config.toml): updates the filesystem image and boots the kernel that
# cargo built. `cargo run -- <qemu-argument>...` passes extra arguments to QEMU.
#
# usage: run.sh <kernel> [<qemu-argument>...]
#
# Set OCTOPOS_KEEP_FS=1 to boot the existing image even if user programs have changed since.
set -e
# Cargo passes the kernel path relative to its working directory if the kernel is below it, which
# normally means the repository root, and as an absolute path otherwise.
cd "$(dirname "$0")/.."

image=target/fs.img

if [ "$OCTOPOS_KEEP_FS" != 1 ] || [ ! -f "$image" ]; then
  scripts/mkfs.sh "$image"
fi

exec scripts/qemu.sh "$image" "$@"
