#!/bin/bash
# Creates (up) or deletes (down) the tap interface that connects octopos to the host. Linux only.
# qemu.sh uses the interface whenever it exists.
#
# usage: net.sh up [--dhcp]
#        net.sh down
#
# --dhcp also starts dnsmasq in the background as a DHCP and DNS server for octopos. It can be added
# while the interface exists. down stops it.

# -E runs the ERR trap for failures inside functions too.
set -eE

TAP_DEV="octopos0"
HOST_IP="192.168.10.1"
DHCP_RANGE="192.168.10.10,192.168.10.100,12h"
DNSMASQ_PID="/run/octopos0-dnsmasq.pid"

usage() {
  echo "usage: net.sh up [--dhcp]" >&2
  echo "       net.sh down" >&2
  exit 1
}

tap_exists() {
  ip link show "$TAP_DEV" > /dev/null 2>&1
}

# Also checks the name, since the pid may belong to another process if dnsmasq has crashed.
dnsmasq_running() {
  [ -f "$DNSMASQ_PID" ] && [ "$(ps -o comm= -p "$(cat "$DNSMASQ_PID")")" = dnsmasq ]
}

create_tap() {
  # Owned by the current user, so that QEMU can open it without root.
  sudo ip tuntap add dev "$TAP_DEV" mode tap user "$(whoami)"
  # Don't leave a half-configured interface behind if a later step fails.
  trap 'sudo ip tuntap del dev "$TAP_DEV" mode tap' ERR
  sudo ip addr add "$HOST_IP/24" dev "$TAP_DEV"
  sudo ip link set "$TAP_DEV" up
}

# dnsmasq hands out addresses, tells dhcpc to use it for DNS, and forwards lookups using the host's
# resolvers. octo.test is answered locally, so `host octo.test` and `ping octo.test` work even when
# outbound traffic is blocked.
#
# It ignores the host's own dnsmasq configuration, stays off the loopback interface, where another
# DNS server may be running, and keeps leases in memory instead of a file.
start_dnsmasq() {
  sudo dnsmasq \
    --conf-file=/dev/null \
    --pid-file="$DNSMASQ_PID" \
    --leasefile-ro \
    --interface="$TAP_DEV" \
    --except-interface=lo \
    --bind-interfaces \
    --no-hosts \
    --host-record="octo.test,$HOST_IP" \
    --dhcp-range="$DHCP_RANGE"
}

up() {
  if tap_exists; then
    echo "$TAP_DEV already exists"
  else
    create_tap
    echo "created $TAP_DEV"
  fi

  if [ "$1" = --dhcp ]; then
    if dnsmasq_running; then
      echo "dnsmasq is already running"
    else
      start_dnsmasq
      echo "started dnsmasq"
    fi
  fi
}

down() {
  # The interface goes first: if QEMU is using it, this fails and dnsmasq keeps serving octopos.
  # Deleting it also removes its address and routes.
  if tap_exists; then
    if ! sudo ip tuntap del dev "$TAP_DEV" mode tap; then
      echo "net.sh: cannot delete $TAP_DEV: quit QEMU first if it is running" >&2
      exit 1
    fi
    echo "deleted $TAP_DEV"
  else
    echo "$TAP_DEV does not exist"
  fi

  if dnsmasq_running; then
    sudo kill "$(cat "$DNSMASQ_PID")"
    echo "stopped dnsmasq"
  fi
  if [ -f "$DNSMASQ_PID" ]; then
    sudo rm -f "$DNSMASQ_PID"
  fi
}

case "$*" in
  up | "up --dhcp") up "$2" ;;
  down) down ;;
  *) usage ;;
esac
