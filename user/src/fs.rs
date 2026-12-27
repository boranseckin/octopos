use core::mem;

use alloc::format;
use alloc::string::{String, ToString};

use kernel::abi::SysError;

use crate::io::{self, Fd, Read, Whence, Write};
use crate::syscall::raw::{self, check, check_unit};
use crate::syscall::validate_path;

pub use kernel::abi::{DIRSIZE, Directory, InodeType, MAXPATH, OpenFlag, Stat};

/// An owned file descriptor for an inode, device or pipe. Closes on drop.
#[derive(Debug)]
pub struct File {
    fd: Fd,
}

impl File {
    /// Opens `path` read-only.
    ///
    /// Corresponds to [`Syscall::Open`](kernel::abi::Syscall::Open).
    pub fn open(path: &str) -> Result<Self, SysError> {
        open(path, OpenFlag::READ_ONLY).map(|fd| Self { fd })
    }

    /// Opens `path` write-only, creating it or truncating it.
    ///
    /// Corresponds to [`Syscall::Open`](kernel::abi::Syscall::Open).
    pub fn create(path: &str) -> Result<Self, SysError> {
        open(
            path,
            OpenFlag::WRITE_ONLY | OpenFlag::CREATE | OpenFlag::TRUNCATE,
        )
        .map(|fd| Self { fd })
    }

    /// Opens `path` write-only for appending, creating it if missing.
    ///
    /// Corresponds to [`Syscall::Open`](kernel::abi::Syscall::Open).
    pub fn append(path: &str) -> Result<Self, SysError> {
        open(
            path,
            OpenFlag::WRITE_ONLY | OpenFlag::CREATE | OpenFlag::APPEND,
        )
        .map(|fd| Self { fd })
    }

    /// Opens `path` with [`OpenFlag`] bits.
    ///
    /// Corresponds to [`Syscall::Open`](kernel::abi::Syscall::Open).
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

    /// Returns the descriptor without giving up ownership.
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
    ///
    /// Corresponds to [`Syscall::Close`](kernel::abi::Syscall::Close).
    pub fn close(self) -> Result<(), SysError> {
        let fd = self.into_fd();
        io::close(fd)
    }

    /// Moves the file's offset and returns the new one.
    ///
    /// Corresponds to [`Syscall::Seek`](kernel::abi::Syscall::Seek).
    pub fn seek(&mut self, offset: isize, whence: Whence) -> Result<usize, SysError> {
        io::seek(self.fd, offset, whence)
    }

    /// Returns the file's metadata.
    ///
    /// Corresponds to [`Syscall::Fstat`](kernel::abi::Syscall::Fstat).
    pub fn stat(&self) -> Result<Stat, SysError> {
        fstat(self.fd)
    }

    /// Returns another owner of the same open file, sharing its offset.
    ///
    /// Corresponds to [`Syscall::Dup`](kernel::abi::Syscall::Dup).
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

/// Opens `path` with [`OpenFlag`] bits and returns the raw descriptor. Prefer [`File`].
///
/// Corresponds to [`Syscall::Open`](kernel::abi::Syscall::Open).
pub fn open(path: &str, flags: usize) -> Result<Fd, SysError> {
    let cpath = validate_path(path)?;
    check(raw::open(cpath.as_ptr(), flags)).map(Fd)
}

/// Creates a device file at `path`.
///
/// Corresponds to [`Syscall::Mknod`](kernel::abi::Syscall::Mknod).
pub fn mknod(path: &str, major: usize, minor: usize) -> Result<(), SysError> {
    let cpath = validate_path(path)?;
    check_unit(raw::mknod(cpath.as_ptr(), major, minor))
}

/// Creates `new` as another name for the file at `old`.
///
/// Corresponds to [`Syscall::Link`](kernel::abi::Syscall::Link).
pub fn link(old: &str, new: &str) -> Result<(), SysError> {
    let cold = validate_path(old)?;
    let cnew = validate_path(new)?;
    check_unit(raw::link(cold.as_ptr(), cnew.as_ptr()))
}

/// Renames `old` file to `new`.
///
/// Corresponds to [`Syscall::Rename`](kernel::abi::Syscall::Rename).
pub fn rename(old: &str, new: &str) -> Result<(), SysError> {
    let cold = validate_path(old)?;
    let cnew = validate_path(new)?;
    check_unit(raw::rename(cold.as_ptr(), cnew.as_ptr()))
}

/// Removes the directory entry at `path`.
///
/// Corresponds to [`Syscall::Unlink`](kernel::abi::Syscall::Unlink).
pub fn unlink(path: &str) -> Result<(), SysError> {
    let cpath = validate_path(path)?;
    check_unit(raw::unlink(cpath.as_ptr()))
}

/// Creates a directory at `path`.
///
/// Corresponds to [`Syscall::Mkdir`](kernel::abi::Syscall::Mkdir).
pub fn mkdir(path: &str) -> Result<(), SysError> {
    let cpath = validate_path(path)?;
    check_unit(raw::mkdir(cpath.as_ptr()))
}

/// Returns the metadata of `fd`.
///
/// Corresponds to [`Syscall::Fstat`](kernel::abi::Syscall::Fstat).
pub fn fstat(fd: Fd) -> Result<Stat, SysError> {
    let mut stat = Stat::default();
    check_unit(raw::fstat(fd.as_raw(), &mut stat as *mut Stat))?;
    Ok(stat)
}

/// Changes the working directory to `path`.
///
/// Corresponds to [`Syscall::Chdir`](kernel::abi::Syscall::Chdir).
pub fn chdir(path: &str) -> Result<(), SysError> {
    let cpath = validate_path(path)?;
    check_unit(raw::chdir(cpath.as_ptr()))
}

/// Returns the path that copying or moving `source` to `target` writes to:
/// - `target/<name of source>` if `target` is a directory,
/// - `target` itself if it is something else or doesn't exist.
pub fn resolve_target(source_path: &str, target_path: &str) -> Result<String, SysError> {
    let source_path = source_path.trim_end_matches('/');

    match File::open(target_path).and_then(|file| file.stat()) {
        Ok(target) if target.typ == InodeType::DIRECTORY => {
            let name = source_path
                .rsplit('/')
                .next()
                .expect("rsplit yields at least once");
            Ok(format!("{}/{name}", target_path.trim_end_matches('/')))
        }

        Ok(_) | Err(SysError::NoEntry) => Ok(target_path.to_string()),

        Err(e) => Err(e),
    }
}
