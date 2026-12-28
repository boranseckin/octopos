use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use kernel::abi::SysError;

use crate::fs::File;
use crate::syscall::raw::{self, check, check_unit};

pub use crate::line::LineEditor;
pub use kernel::abi::{CONSOLE, Ioctl, NOFILE, Whence};

/// A file descriptor returned by or passed to syscalls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fd(pub usize);

impl Fd {
    pub const STDIN: Fd = Fd(0);
    pub const STDOUT: Fd = Fd(1);
    pub const STDERR: Fd = Fd(2);

    /// Returns the raw file descriptor number.
    pub fn as_raw(&self) -> usize {
        self.0
    }
}

impl core::fmt::Display for Fd {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.0, f)
    }
}

/// Duplicates `fd` into the lowest free descriptor.
///
/// Corresponds to [`Syscall::Dup`](kernel::abi::Syscall::Dup).
pub fn dup(fd: Fd) -> Result<Fd, SysError> {
    check(raw::dup(fd.as_raw())).map(Fd)
}

/// Closes `fd`.
///
/// Corresponds to [`Syscall::Close`](kernel::abi::Syscall::Close).
pub fn close(fd: Fd) -> Result<(), SysError> {
    check_unit(raw::close(fd.as_raw()))
}

/// Sends the device-specific command `cmd` with `arg` to `fd` and returns its result.
///
/// Corresponds to [`Syscall::Ioctl`](kernel::abi::Syscall::Ioctl).
pub fn ioctl(fd: Fd, cmd: usize, arg: usize) -> Result<usize, SysError> {
    check(raw::ioctl(fd.as_raw(), cmd, arg))
}

/// Creates a pipe and returns its read and write ends.
///
/// Corresponds to [`Syscall::Pipe`](kernel::abi::Syscall::Pipe).
pub fn pipe() -> Result<(File, File), SysError> {
    let mut fds = [0usize; 2];
    check_unit(raw::pipe(fds.as_mut_ptr()))?;
    // SAFETY: fds are distinct and have no other owners
    unsafe { Ok((File::from_fd(Fd(fds[0])), File::from_fd(Fd(fds[1])))) }
}

/// Reads into `buf` and returns the number of bytes read, 0 at end of file.
///
/// Corresponds to [`Syscall::Read`](kernel::abi::Syscall::Read).
pub fn read(fd: Fd, buf: &mut [u8]) -> Result<usize, SysError> {
    check(raw::read(fd.as_raw(), buf.as_mut_ptr(), buf.len()))
}

/// Writes `buf` and returns the number of bytes written.
///
/// Corresponds to [`Syscall::Write`](kernel::abi::Syscall::Write).
pub fn write(fd: Fd, buf: &[u8]) -> Result<usize, SysError> {
    check(raw::write(fd.as_raw(), buf.as_ptr(), buf.len()))
}

/// Moves the offset of `fd` and returns the new offset.
///
/// Corresponds to [`Syscall::Seek`](kernel::abi::Syscall::Seek).
pub fn seek(fd: Fd, offset: isize, whence: Whence) -> Result<usize, SysError> {
    check(raw::seek(fd.as_raw(), offset as usize, whence as usize))
}

/// Implemented by readable byte sources, analogous to `std::io::Read`.
pub trait Read {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SysError>;

    /// Reads until `buf` is fully filled, retrying on short reads.
    /// Returns `SysError::IoError` if EOF is reached before `buf` is exhausted.
    fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<(), SysError> {
        while !buf.is_empty() {
            let n = self.read(buf)?;
            if n == 0 {
                return Err(SysError::IoError);
            }
            buf = &mut buf[n..];
        }
        Ok(())
    }
}

/// Implemented by writable byte sinks, analogous to `std::io::Write`.
pub trait Write {
    fn write(&mut self, buf: &[u8]) -> Result<usize, SysError>;

    /// Writes all of `buf`, retrying after partial writes.
    fn write_all(&mut self, mut buf: &[u8]) -> Result<(), SysError> {
        while !buf.is_empty() {
            let n = self.write(buf)?;
            buf = &buf[n..];
        }
        Ok(())
    }
}

pub struct Stdin;

impl Read for Stdin {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SysError> {
        read(Fd::STDIN, buf)
    }
}

pub struct Stdout;

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> Result<usize, SysError> {
        write(Fd::STDOUT, buf)
    }
}

/// `core::fmt::Write` delegates to our binary `Write` impl, so the `print!`
/// and `write!` formatting macros share the same code path as `write_all`.
impl core::fmt::Write for Stdout {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.write_all(s.as_bytes()).map_err(|_| core::fmt::Error)
    }
}

pub struct Stderr;

impl Write for Stderr {
    fn write(&mut self, buf: &[u8]) -> Result<usize, SysError> {
        write(Fd::STDERR, buf)
    }
}

impl core::fmt::Write for Stderr {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.write_all(s.as_bytes()).map_err(|_| core::fmt::Error)
    }
}

/// Buffers reads from `R`, analogous to `std::io::BufReader`.
///
/// It reads ahead, so dropping it loses any bytes that were buffered but not yet returned.
#[derive(Debug)]
pub struct BufReader<R> {
    inner: R,
    buffer: Box<[u8]>,
    /// start of the unread bytes in `buffer`
    start: usize,
    /// end of the unread bytes in `buffer`
    end: usize,
}

impl<R: Read> BufReader<R> {
    const CAPACITY: usize = 4096;

    pub fn new(inner: R) -> Self {
        Self::with_capacity(Self::CAPACITY, inner)
    }

    pub fn with_capacity(capacity: usize, inner: R) -> Self {
        assert!(capacity > 0, "capacity must be greater than zero");

        Self {
            inner,
            // use heap allocation since default capacity is big
            buffer: vec![0u8; capacity].into_boxed_slice(),
            start: 0,
            end: 0,
        }
    }

    /// Appends bytes to `buf` up to and including `delimiter`, or up to the end of the input.
    /// Returns the number of bytes appended, which is 0 only at the end of the input.
    pub fn read_until(&mut self, delimiter: u8, buf: &mut Vec<u8>) -> Result<usize, SysError> {
        let mut total = 0;
        let mut byte = [0u8];

        while self.read(&mut byte)? > 0 {
            buf.push(byte[0]);
            total += 1;

            if byte[0] == delimiter {
                break;
            }
        }

        Ok(total)
    }
}

impl<R: Read> Read for BufReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SysError> {
        if self.start == self.end {
            let n = self.inner.read(&mut self.buffer)?;
            self.start = 0;
            self.end = n;
        }

        let count = (self.end - self.start).min(buf.len());
        buf[..count].copy_from_slice(&self.buffer[self.start..self.start + count]);
        self.start += count;
        Ok(count)
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        <$crate::io::Stdout as core::fmt::Write>::write_fmt(
            &mut $crate::io::Stdout,
            format_args!($($arg)*),
        ).unwrap()
    };
}

#[macro_export]
macro_rules! println {
    () => {
        $crate::print!("\n")
    };

    ($($arg:tt)*) => {
        $crate::print!("{}\n", core::format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! eprint {
    ($($arg:tt)*) => {
        <$crate::io::Stderr as core::fmt::Write>::write_fmt(
            &mut $crate::io::Stderr,
            format_args!($($arg)*),
        ).unwrap()
    };
}

#[macro_export]
macro_rules! eprintln {
    () => {
        $crate::eprint!("\n")
    };

    ($($arg:tt)*) => {
        $crate::eprint!("{}\n", core::format_args!($($arg)*))
    };
}
