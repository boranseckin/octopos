# Changelog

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
