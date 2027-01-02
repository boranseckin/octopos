# octopos

xv6 for RISC-V in Rust

[![octopos booting and running a shell session][demo-gif]][demo-mp4]

[demo-gif]: https://file.boranseckin.com/s/octopos/demo.gif
[demo-mp4]: https://file.boranseckin.com/s/octopos/demo.mp4

## Current State

The kernel boots, initializes all subsystems, and runs a full userspace environment including a
shell with pipes, redirections, background jobs, and an interactive line editor with persistent
history. Memory management includes lazy page allocation and copy-on-write fork. An e1000 driver and
a small IPv4 stack (ARP, ICMP, UDP, routing) let it get an address over DHCP, resolve names over
DNS, set its clock over NTP, and ping hosts.

Run the test suite with `./scripts/test.sh`. It boots a separate image that runs every program in
`user/testbin/` and powers off.

## Usage

### Prerequisites

- Rust nightly toolchain
- qemu-system-riscv64
- riscv64-elf-gdb (for debugging)
- iproute2 and dnsmasq (optional, for a real network link on Linux)

### Build and Run

```bash
# Build everything, create the filesystem image and run in QEMU
cargo run --release
```

The filesystem image, `target/fs.img`, is kept between runs until a user program changes. It is then
replaced, and files created in octopos are lost. Set `OCTOPOS_KEEP_FS=1` to boot the existing image
anyway, or delete it to start with a new one.

### Networking

By default, octopos uses the NAT and DHCP server built into QEMU. It can reach the internet without
any setup, but the host can't reach octopos.

For a real link to the host on Linux, create the `octopos0` interface. `cargo run` uses it whenever
it exists:

```bash
./scripts/net.sh up --dhcp   # create the interface and start dnsmasq
./scripts/net.sh down        # stop dnsmasq and delete the interface
```

`dnsmasq` gives octopos an address and answers its DNS queries using the host's resolvers. It also
resolves `octo.test` to the host, so `ping octo.test` works without internet access. Leave out
`--dhcp` to run your own server or configure octopos by hand. The logs are in the system log
(`journalctl -t dnsmasq -t dnsmasq-dhcp`).

This link only reaches the host, since `net.sh` doesn't set up forwarding or NAT. Use
`OCTOPOS_NET=user` to reach the internet while the interface exists.

Set `OCTOPOS_NET` to choose the backend yourself: `user` for QEMU's NAT, `tap` for `octopos0`, or
`vmnet` for the NAT and DHCP server provided by macOS, which lets the host reach octopos but runs
QEMU with `sudo`.

```bash
OCTOPOS_NET=vmnet cargo run --release
```

### Debugging

Arguments after `--` are passed to QEMU. `-s` opens a GDB server on `tcp::1234`, and `-S` halts the
kernel at startup until a debugger connects:

```bash
cargo run -- -s -S   # build with debug info; QEMU starts frozen, waiting for GDB

# in a second terminal:
riscv64-elf-gdb      # .gdbinit connects to port 1234 and loads symbols automatically
```

To debug a kernel that is already running, press `Ctrl-A C` to open the QEMU monitor and enter
`gdbserver`.

## Development Stages

A kernel's subsystems have deep interdependencies, making it non-trivial to find an order in which
they can be built incrementally. This is the sequence I followed, though stubs and `todo!()`s were
often needed to break circular dependencies.

The stages end with networking, the last major subsystem. Later work improves on this base in no
particular order, so it is not listed as stages. See [CHANGELOG.md](CHANGELOG.md) instead.

### Stage 1: Boot & Hardware

1. Entry point at 0x80000000 — per-CPU stack setup
2. Machine-mode start — privilege mode config, interrupt delegation, timer init
3. Supervisor-mode main — hart 0 initializes subsystems, other harts wait
4. Console/UART driver — polling TX/RX; UART hardware configured for interrupts
5. PLIC interrupt controller — external interrupt routing and claim/complete

### Stage 2: Memory Management

1. Physical memory allocator — buddy allocator (`buddy-alloc` crate)
2. Sv39 page tables — 3-level page table walk, map, unmap
3. Kernel virtual memory (Kvm) — identity-map kernel, devices, trampoline
4. User virtual memory (Uvm) — per-process page tables

### Stage 3: Processes & Scheduling

1. Synchronization — spinlocks, `OnceLock`
2. Process control blocks — fixed pool of 64 processes with spinlock-protected state
3. Trampoline & trap frames — user/kernel transition via shared trampoline page
4. Trap handling — user traps (syscall, interrupt, fault) and kernel traps
5. Context switch (`swtch`) — callee-saved register save/restore
6. Scheduler — round-robin scheduling with sleep/wakeup

### Stage 4: Syscalls & Process Management

1. Syscall dispatcher — parse a7 register for syscall number
2. Console read/write — user-facing I/O with interrupt-driven RX
3. fork() — clone process, copy memory
4. wait() — wait for child exit, reparent logic
5. exit(), kill(), getpid()
6. sleep() — user-space sleep
7. uptime() — return elapsed time since boot
8. grow() — grow/shrink process heap

### Stage 5: VirtIO & Block Layer

1. VirtIO disk driver
2. Buffer cache — block caching layer
3. Disk interrupt handling
4. Sleep locks — non-blocking locks that yield the CPU while waiting, for long-held resources

### Stage 6: File System

1. Logging layer — write-ahead logging for crash recovery
2. Superblock — filesystem metadata
3. Inode layer — on-disk inode structure, read/write
4. Directory layer — directory operations
5. Path name resolution
6. File descriptor abstraction and device table

### Stage 7: File Syscalls

1. open(), close() — open a file by path, release a file descriptor
2. read(), write() — read/write file data by file descriptor
3. fstat() — query file metadata (type, size, inode number)
4. link(), unlink() — create/remove a directory entry for an inode
5. mkdir(), chdir() — create a directory, change working directory
6. mknod() — create a special file bound to a device major/minor number
7. dup() — duplicate a file descriptor to the lowest available slot

### Stage 8: exec & User Space

1. exec() syscall — load ELF binary, set up new address space
2. Cargo workspace restructuring — kernel/user crate split, per-crate build scripts and linker scripts
3. User space crate — syscall wrappers, panic handler
4. /init program — first userspace process (opens console, forks and execs shell)
5. Shell — pipes, redirections, background jobs, built-ins (cd, exit)

### Stage 9: Pipes & Advanced Features

1. pipe() — create a unidirectional channel, returning a read/write file descriptor pair
2. Console as device file
3. Multi-hart scheduling

### Stage 10: Memory Optimizations

1. Lazy page allocation — grow() pages are allocated on first access via the page fault handler
2. Copy-on-write fork — fork() pages marked read-only with a COW bit are copied privately on first write

### Stage 11: Interactive Shell

1. ioctl() syscall — device control interface; console supports raw mode and foreground PID for Ctrl-C delivery
2. Line editor — cursor movement, rich word editing, history, ANSI arrow keys
3. User-space I/O traits — `Read` and `Write` over `Fd`, `Stdin`, `Stdout`, `Stderr`

### Stage 12: Networking

1. PCI enumeration and e1000 driver — find the network card, set up descriptor rings and interrupts
2. interface() — interface registry, address assignments, and loopback device
3. ARP — physical address resolution with caching for outbound ethernet frames
4. IPv4, ICMP, UDP — header parsing and checksum validation, header construction for outgoing packets
5. Kernel replies — answers pings and unbound UDP ports without a user process
6. socket(), send(), receive() — UDP, ping and raw packet sockets with fan-out
7. route() — editable routing table and the `ip` tool
8. DHCP client — user-space `dhcpc` as a background task for each interface
9. DNS — user-space stub resolver, `host`, and `ping <name>`
