#!/bin/bash
# Builds user space and writes a filesystem image with every program in user/bin/ and the files
# named. An image already made from the same files is left alone, with everything octopos has
# written to it since. Otherwise it is replaced. Delete the image to force a new one.
#
# usage: mkfs.sh <image> [<file>...]
#
# Relative paths start at the repository root.
set -e
cd "$(dirname "$0")/.."

if [ $# -lt 1 ]; then
  echo "usage: mkfs.sh <image> [<file>...]" >&2
  exit 1
fi

image=$1
shift

# Always a release build, even for a debug kernel: debug binaries can exceed the maximum file size.
cargo build --release --package user

bins=()
for source in user/bin/*.rs; do
  bins+=("target/riscv64gc-unknown-none-elf/release/$(basename "$source" .rs)")
done

# mkfs runs on the host, so override the default target in .cargo/config.toml.
host=$(rustc -vV | grep host | cut -d' ' -f2)
cargo build --release --manifest-path mkfs/Cargo.toml --target "$host"
mkfs=mkfs/target/$host/release/mkfs

files=("${bins[@]}" LICENSE "$@")

# octopos writes to the image while it runs, so the image's modification time doesn't tell whether
# it is older than the files. Compare their checksums with the ones saved when it was made. mkfs is
# included because it decides the disk layout.
sums=$image.sums
new_sums=$(cksum "$mkfs" "${files[@]}")

if [ -f "$image" ] && [ -f "$sums" ] && [ "$new_sums" = "$(cat "$sums")" ]; then
  echo "$image is up to date"
  exit 0
fi

# Save the checksums last, so that an interrupted run leaves an image that will be replaced.
rm -f "$sums"
"$mkfs" "$image" "${files[@]}"
echo "$new_sums" > "$sums"
