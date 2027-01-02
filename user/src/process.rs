use core::fmt::Display;
use core::iter;
use core::ptr;
use core::time::Duration;

use alloc::vec::Vec;

use kernel::abi::SysError;

use crate::syscall::raw::{self, check, check_unit};
use crate::syscall::{as_millis_ceil, table_iter, validate_path};

pub use kernel::abi::{ExitStatus, KillCause, MAXARG, ProcName, ProcOp, ProcState, RawProc};

/// A process table entry, decoded from [`RawProc`].
#[derive(Debug, Clone, Copy)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub state: ProcState,
    pub name: ProcName,
    pub size: usize,
    pub killed: bool,
    pub kernel: bool,
}

impl TryFrom<RawProc> for ProcInfo {
    type Error = SysError;

    fn try_from(value: RawProc) -> Result<Self, Self::Error> {
        Ok(Self {
            pid: value.pid,
            ppid: value.ppid,
            state: ProcState::try_from(value.state)?,
            name: value.name,
            size: value.size as usize,
            killed: value.killed != 0,
            kernel: value.kernel != 0,
        })
    }
}

/// Creates a child process. Returns the child's pid in the parent and 0 in the child.
///
/// Corresponds to [`Syscall::Fork`](kernel::abi::Syscall::Fork).
pub fn fork() -> Result<usize, SysError> {
    check(raw::fork())
}

/// Replaces the current process image with the program at `path`.
///
/// `argv` contains the argument strings. This function packs them into a contiguous
/// stack buffer with null terminators and builds the pointer array expected by the kernel.
///
/// Returns `SysError` because if `exec` returns at all, it failed.
///
/// Corresponds to [`Syscall::Exec`](kernel::abi::Syscall::Exec).
pub fn exec(path: &str, argv: &[&str]) -> SysError {
    let cpath = match validate_path(path) {
        Ok(cpath) => cpath,
        Err(e) => return e,
    };

    if argv.len() >= MAXARG {
        return SysError::InvalidArgument;
    }

    let total = argv.iter().map(|a| a.len() + 1).sum();
    let mut buf = Vec::with_capacity(total);
    let mut offsets = Vec::with_capacity(argv.len());

    for arg in argv.iter() {
        // record when this arg started
        offsets.push(buf.len());
        // push the arg and a null byte after
        buf.extend_from_slice(arg.as_bytes());
        buf.push(0);
    }

    // turn offsets into pointers and append one null byte
    let ptrs: Vec<_> = offsets
        .iter()
        .map(|&o| buf[o..].as_ptr())
        .chain(iter::once(ptr::null()))
        .collect();

    let ret = raw::exec(cpath.as_ptr(), ptrs.as_ptr());
    // exec only returns on failure
    SysError::from_code((-ret) as u16)
}

/// Exits with `code`.
///
/// Corresponds to [`Syscall::Exit`](kernel::abi::Syscall::Exit).
pub fn exit(code: u8) -> ! {
    raw::exit(code)
}

/// Prints `msg` to stderr and exits with code 1.
pub fn exit_with_msg(msg: impl Display) -> ! {
    eprintln!("{}", msg);
    exit(1);
}

/// Unwraps a value, or exits with error code for a failure a correct program can expect.
/// Unwrap directly using `expect()` where failure means a bug.
pub trait OrExit<T>: Sized {
    /// Returns the value, or prints `msg` to `Stderr`, followed by the error if there is one,
    /// and exits with code 1.
    fn or_exit(self, msg: impl Display) -> T {
        self.or_exit_with_code(msg, 1)
    }

    /// Returns the value, or prints `msg` to `Stderr`, followed by the error if there is one,
    /// and exits with `code`.
    fn or_exit_with_code(self, msg: impl Display, code: u8) -> T;
}

impl<T, E: Display> OrExit<T> for Result<T, E> {
    fn or_exit_with_code(self, msg: impl Display, code: u8) -> T {
        match self {
            Ok(value) => value,
            Err(error) => {
                eprintln!("{msg} ({error})");
                exit(code);
            }
        }
    }
}

impl<T> OrExit<T> for Option<T> {
    fn or_exit_with_code(self, msg: impl Display, code: u8) -> T {
        match self {
            Some(value) => value,
            None => {
                eprintln!("{msg}");
                exit(code);
            }
        }
    }
}

/// Waits for a child to exit and returns its pid and exit status.
///
/// Corresponds to [`Syscall::Wait`](kernel::abi::Syscall::Wait).
pub fn wait() -> Result<(usize, ExitStatus), SysError> {
    let mut status = 0u32;
    let ret = check(raw::wait(&mut status as *mut u32))?;
    Ok((ret, ExitStatus::try_from(status)?))
}

/// Kills process `pid` with `cause`.
///
/// Corresponds to [`Syscall::Kill`](kernel::abi::Syscall::Kill).
pub fn kill(pid: usize, cause: KillCause) -> Result<(), SysError> {
    check_unit(raw::kill(pid, cause as u8))
}

/// Returns the calling process's pid.
///
/// Corresponds to [`Syscall::Getpid`](kernel::abi::Syscall::Getpid).
pub fn getpid() -> usize {
    raw::getpid() as usize
}

/// Grows or shrinks the heap by `n` bytes and returns the previous end.
/// Pages are allocated lazily upon first access. For immediate allocation, use [`grow_eager`]
/// instead.
///
/// Corresponds to [`Syscall::Grow`](kernel::abi::Syscall::Grow).
pub fn grow(n: isize) -> Result<usize, SysError> {
    check(raw::grow(n as usize, false))
}

/// Like [`grow`], but allocates the new pages immediately, failing with `OutOfMemory` if there
/// aren't enough.
///
/// Only whole new pages are allocated. If the heap ended partway through a page that was never
/// touched, that page stays lazy.
///
/// Corresponds to [`Syscall::Grow`](kernel::abi::Syscall::Grow).
pub fn grow_eager(n: isize) -> Result<usize, SysError> {
    check(raw::grow(n as usize, true))
}

/// Sleeps for `duration` long.
///
/// Corresponds to [`Syscall::Sleep`](kernel::abi::Syscall::Sleep).
pub fn sleep(duration: Duration) -> Result<(), SysError> {
    check_unit(raw::sleep(as_millis_ceil(duration)))
}

/// Returns the process in table slot `index`, or `None` if the slot is unused.
/// Iterate until `NoEntry`, or use [`proc_iter`].
///
/// Corresponds to [`ProcOp::Get`].
pub fn proc_get(index: usize) -> Result<Option<ProcInfo>, SysError> {
    let mut raw_proc = RawProc::default();

    check(raw::proc_get(&mut raw_proc as *mut RawProc, index))?;

    if raw_proc.state == ProcState::Unused as u8 {
        return Ok(None);
    }

    Ok(Some(ProcInfo::try_from(raw_proc)?))
}

/// Wraps [`proc_get`] to return an iterator over every process. Unused slots are skipped.
///
/// Iterator fetches items lazily. Processes running throughout are never skipped, but one that
/// starts or exits during the iteration may or may not appear.
pub fn proc_iter() -> impl Iterator<Item = Result<ProcInfo, SysError>> {
    table_iter(proc_get).filter_map(Result::transpose)
}

/// Powers off the machine; QEMU exits with status `code`.
///
/// Corresponds to [`Syscall::Poweroff`](kernel::abi::Syscall::Poweroff).
pub fn poweroff(code: u32) -> ! {
    raw::poweroff(code)
}

/// Reboots the machine.
///
/// Corresponds to [`Syscall::Reboot`](kernel::abi::Syscall::Reboot).
pub fn reboot() -> ! {
    raw::reboot()
}
