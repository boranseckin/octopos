use core::mem;

use kernel::abi::SysError;

use crate::io::{self, Fd, Read, Whence, Write};
use crate::syscall::{check, check_unit, raw, validate_path};

pub use kernel::abi::{DIRSIZE, Directory, InodeType, MAXPATH, OpenFlag, Stat};

/// An owned file descriptor for an inode, device or pipe. Closes on drop.
#[derive(Debug)]
pub struct File {
    fd: Fd,
}

impl File {
    /// Opens `path` read-only.
    pub fn open(path: &str) -> Result<Self, SysError> {
        open(path, OpenFlag::READ_ONLY).map(|fd| Self { fd })
    }

    /// Opens `path` write-only, creating it or truncating it.
    pub fn create(path: &str) -> Result<Self, SysError> {
        open(
            path,
            OpenFlag::WRITE_ONLY | OpenFlag::CREATE | OpenFlag::TRUNCATE,
        )
        .map(|fd| Self { fd })
    }

    /// Opens `path` write-only for appending, creating it if missing.
    pub fn append(path: &str) -> Result<Self, SysError> {
        open(
            path,
            OpenFlag::WRITE_ONLY | OpenFlag::CREATE | OpenFlag::APPEND,
        )
        .map(|fd| Self { fd })
    }

    /// Opens `path` with raw `OpenFlag` bits.
    pub fn open_with(path: &str, flags: usize) -> Result<Self, SysError> {
        open(path, flags).map(|fd| Self { fd })
    }

    /// Takes ownership of `fd`.
    ///
    /// # Safety
    /// `fd` must be open, and nothing else may close it or wrap it in another owner.
    pub unsafe fn from_fd(fd: Fd) -> Self {
        Self { fd }
    }

    pub fn as_fd(&self) -> Fd {
        self.fd
    }

    /// Gives up ownership without closing. This is the only way to keep an fd number,
    /// e.g. for xv6 lowest-fd redirection.
    pub fn into_fd(self) -> Fd {
        let fd = self.fd;
        mem::forget(self);
        fd
    }

    /// Closes and reports the error that `Drop` would discard.
    pub fn close(self) -> Result<(), SysError> {
        let fd = self.into_fd();
        io::close(fd)
    }

    pub fn seek(&mut self, offset: isize, whence: Whence) -> Result<usize, SysError> {
        io::seek(self.fd, offset, whence)
    }

    pub fn stat(&self) -> Result<Stat, SysError> {
        let mut st = Stat::default();
        fstat(self.fd, &mut st)?;
        Ok(st)
    }

    pub fn try_clone(&self) -> Result<Self, SysError> {
        io::dup(self.fd).map(|fd| Self { fd })
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let _ = io::close(self.fd);
    }
}

impl Read for File {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, SysError> {
        io::read(self.fd, buf)
    }
}

impl Write for File {
    fn write(&mut self, buf: &[u8]) -> Result<usize, SysError> {
        io::write(self.fd, buf)
    }
}

pub fn open(path: &str, flags: usize) -> Result<Fd, SysError> {
    let cpath = validate_path(path)?;
    check(raw::open(cpath.as_ptr(), flags)).map(Fd)
}

pub fn mknod(path: &str, major: usize, minor: usize) -> Result<(), SysError> {
    let cpath = validate_path(path)?;
    check_unit(raw::mknod(cpath.as_ptr(), major, minor))
}

pub fn link(old: &str, new: &str) -> Result<(), SysError> {
    let cold = validate_path(old)?;
    let cnew = validate_path(new)?;
    check_unit(raw::link(cold.as_ptr(), cnew.as_ptr()))
}

pub fn unlink(path: &str) -> Result<(), SysError> {
    let cpath = validate_path(path)?;
    check_unit(raw::unlink(cpath.as_ptr()))
}

pub fn mkdir(path: &str) -> Result<(), SysError> {
    let cpath = validate_path(path)?;
    check_unit(raw::mkdir(cpath.as_ptr()))
}

pub fn fstat(fd: Fd, stat: &mut Stat) -> Result<(), SysError> {
    check_unit(raw::fstat(fd.as_raw(), stat as *mut Stat))
}

pub fn chdir(path: &str) -> Result<(), SysError> {
    let cpath = validate_path(path)?;
    check_unit(raw::chdir(cpath.as_ptr()))
}
