# Changelog

## Unreleased

### Breaking

- `uptime` in the user library moved from `user::process` to `user::time`.
- The `sbrk` syscall and its user library function are now called `grow`.

### Added

- A wall clock that starts from the hardware clock, with syscalls to read and set it.
- `date`, which prints or sets the time.
- `ntpd`, which starts at boot and keeps the clock correct over the network.
- `DateTime` in the user library.
- `grow_eager`, which allocates heap memory immediately and fails if there isn't enough.

### Fixed

- Programs can no longer crash the kernel by growing or shrinking their heap past its limits.
- A possible deadlock between printing in the kernel and the UART interrupt.

## 1.6.0 - 2026-12-30

### Breaking

- The disk format changed, so existing filesystem images must be recreated.
- The `uptime` syscall returns nanoseconds instead of milliseconds.
- File names over 60 bytes are rejected instead of truncated.

### Added

- `cp`, `mv`, `grep`, `head` and `tail`.
- Renaming files and directories.
- `sh` runs commands from a file or standard input, ignores `#` comments and exits with the status
  of the last command.
- `BufReader` in the user library.

### Changed

- File names can be up to 60 bytes long, up from 14.
- `uptime` has a resolution of 100 ns, and `ping` reports fractions of a millisecond.
- `cargo run` updates the filesystem image when needed and works without network setup.
- Tests can be run by name.

### Fixed

- Syscalls no longer write to read-only or copy-on-write pages.
- Touching newly grown heap no longer kills the process when its page table doesn't exist yet.
- Files can no longer be looked up or created in a removed directory.
- `link` and `unlink` no longer leak inodes on some errors.

## 1.5.0 - 2026-12-23

### Breaking

- `sleep`, `uptime` and socket receive timeouts use milliseconds instead of ticks, and `Duration`
  in the user library.
- `wait` reports an exit code or a kill cause, `kill` takes a cause, and exit codes are 8 bits.
- Ioctl numbers are grouped by device.
- `open` rejects unknown or conflicting flags.
- User programs declare their main function with `entry!`, and `Args` no longer counts the
  program name.

### Added

- `ps` and `reboot`.
- Shell history that persists across reboots.
- `seek`, and appending to files.
- `File` and `Socket` types that close on drop.
- Kernel stack overflow detection.
- Documentation for every syscall in `kernel::abi`.

### Changed

- A user panic aborts the process, and writing to a pipe without readers kills the writer.
- `sh` reports why a program was killed.

### Fixed

- Output from background programs no longer stalls until the next key press.
- A bad status pointer passed to `wait` no longer panics the kernel.
- Kernel threads can no longer be killed from user space.
- Deeply nested or overly long shell commands are rejected instead of crashing the shell.
- `exec` no longer accepts one argument too many.

### Removed

- The `demo` and `primes` programs.
