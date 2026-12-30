#!/bin/bash
# Boots a kernel in QEMU with a filesystem image. Extra arguments are passed to QEMU.
#
# usage: qemu.sh <image> <kernel> [<qemu-argument>...]
#
# Relative paths start at the repository root. OCTOPOS_NET selects the network backend:
#   user   QEMU's built-in NAT and DHCP server; needs no setup or root, but the host can't reach
#          octopos
#   tap    the octopos0 interface created by `net.sh up` (Linux)
#   vmnet  NAT with a DHCP server provided by macOS; runs QEMU as root (macOS)
# The default is tap if octopos0 exists, and user otherwise.
set -e
cd "$(dirname "$0")/.."

if [ $# -lt 2 ]; then
  echo "usage: qemu.sh <image> <kernel> [<qemu-argument>...]" >&2
  exit 1
fi

image=$1
kernel=$2
shift 2

tap_path=/sys/class/net/octopos0

if [ -n "$OCTOPOS_NET" ]; then
  net=$OCTOPOS_NET
elif [ -e "$tap_path" ]; then
  net=tap
else
  net=user
fi
echo "network: $net"

sudo=()
case "$net" in
  tap)
    if [ ! -e "$tap_path" ]; then
      echo "qemu.sh: octopos0 not found: run scripts/net.sh up" >&2
      exit 1
    fi
    netdev="tap,id=net0,ifname=octopos0,script=,downscript="
    ;;
  vmnet)
    netdev="vmnet-shared,id=net0,start-address=192.168.10.1,end-address=192.168.10.254,subnet-mask=255.255.255.0"
    # Only QEMU needs root. Running cargo as root would leave root-owned files in target/.
    sudo=(sudo)
    ;;
  user)
    netdev="user,id=net0"
    ;;
  *)
    echo "qemu.sh: invalid OCTOPOS_NET $net (tap, vmnet or user)" >&2
    exit 1
    ;;
esac

exec "${sudo[@]}" qemu-system-riscv64 \
  -machine virt \
  -bios none \
  -m 256M \
  -smp 4 \
  -nographic \
  -cpu rv64,zkr=true \
  -global virtio-mmio.force-legacy=false \
  -drive "file=$image,if=none,format=raw,id=x0" \
  -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 \
  -netdev "$netdev" \
  -device e1000,netdev=net0,bus=pcie.0,romfile= \
  -kernel "$kernel" \
  "$@"
