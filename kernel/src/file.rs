use core::{mem, slice};

use alloc::sync::Arc;

use crate::console::Console;
use crate::fs::{self, BSIZE, FsError, Inode};
use crate::log::Operation;
use crate::net::socket::{SockAddr, Socket};
use crate::param::{MAXOPBLOCKS, NDEV, NFILE};
use crate::pipe::Pipe;
use crate::sleeplock::SleepLock;
use crate::spinlock::SpinLock;
use crate::syscall::SysError;
use crate::trap::ms_to_ticks;
use crate::vm::VA;
use crate::{proc, syscall};

#[derive(Debug, Clone)]
pub enum FileType {
    None,
    Pipe { pipe: Arc<Pipe> },
    Inode { inode: Inode },
    Device { inode: Inode, major: u16 },
    Socket { socket: Socket },
}

/// File metadata protected by table-wide spinlock
#[derive(Debug, Clone)]
pub struct FileMeta {
    pub ref_count: usize,
}

/// Per-file mutable state protected by per-file sleeplock
#[derive(Debug, Clone)]
pub struct FileInner {
    pub readable: bool,
    pub writeable: bool,
    pub append: bool,
    pub r#type: FileType,
    /// Index into the file table.
    pub offset: u32,
}

impl FileInner {
    const fn new() -> Self {
        Self {
            readable: false,
            writeable: false,
            append: false,
            r#type: FileType::None,
            offset: 0,
        }
    }
}

pub static FILE_TABLE: FileTable = FileTable::new();

/// Global file table
#[derive(Debug)]
pub struct FileTable {
    /// Protects allocation and reference counts
    pub meta: SpinLock<[FileMeta; NFILE]>,
    /// Per-file locks for concurrent access to different files
    pub inner: [SleepLock<FileInner>; NFILE],
}

impl FileTable {
    const fn new() -> Self {
        let meta = SpinLock::new([const { FileMeta { ref_count: 0 } }; NFILE], "filetable");

        let inner = [const { SleepLock::new(FileInner::new(), "file") }; NFILE];

        Self { meta, inner }
    }
}

/// File handle, just an index into the `FileTable`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub id: usize,
}

impl File {
    /// Allocates a file structure.
    pub fn alloc() -> fs::Result<Self> {
        let mut meta = FILE_TABLE.meta.lock();

        for (i, meta) in meta.iter_mut().enumerate() {
            if meta.ref_count == 0 {
                meta.ref_count = 1;

                return Ok(Self { id: i });
            }
        }

        err!(FsError::OutOfFile);
    }

    /// Incremets the reference count for the file.
    pub fn dup(&mut self) -> Self {
        let meta = &mut FILE_TABLE.meta.lock()[self.id];

        assert!(meta.ref_count >= 1, "filedup");

        meta.ref_count += 1;

        self.clone()
    }

    /// Decrements the reference count and closes the file if it reaches 0.
    pub fn close(&mut self) {
        let mut meta_guard = FILE_TABLE.meta.lock();
        let meta = &mut meta_guard[self.id];

        assert!(meta.ref_count >= 1, "fileclose");

        meta.ref_count -= 1;
        if meta.ref_count > 0 {
            return;
        }

        let inner_copy = {
            let mut inner = FILE_TABLE.inner[self.id].lock();

            meta.ref_count = 0;
            let copy = mem::replace(&mut *inner, FileInner::new());

            drop(meta_guard);
            copy
        }; // drop both inner and meta locks

        match inner_copy.r#type {
            FileType::None => {}
            FileType::Pipe { pipe } => {
                pipe.close(inner_copy.writeable);
            }
            FileType::Inode { inode } | FileType::Device { inode, .. } => {
                let _op = Operation::begin();
                inode.put();
            }
            FileType::Socket { socket } => socket.close(),
        }
    }

    /// Gets metadata about file.
    pub fn stat(&self, addr: VA) -> syscall::Result<()> {
        let file_inner = FILE_TABLE.inner[self.id].lock();

        match &file_inner.r#type {
            FileType::Inode { inode } | FileType::Device { inode, .. } => {
                let inode_inner = inode.lock();
                let stat = inode.stat(&inode_inner);
                inode.unlock(inode_inner);

                proc::copy_struct_to_user(&stat, addr)?;

                Ok(())
            }
            _ => err!(SysError::BadDescriptor),
        }
    }

    /// Reads from file.
    pub fn read(&self, addr: VA, n: usize) -> syscall::Result<usize> {
        let mut file_inner = FILE_TABLE.inner[self.id].lock();

        ensure!(file_inner.readable, SysError::BadDescriptor);

        // Only inode arm keeps the file lock (to protect offset).
        // Other arms release it before blocking on read.
        match &mut file_inner.r#type {
            FileType::None => panic!("fileread"),

            FileType::Pipe { pipe } => {
                let pipe = Arc::clone(pipe);
                drop(file_inner);
                pipe.read(addr, n)
            }

            FileType::Inode { inode } => {
                let inode = inode.clone();
                let mut inode_inner = inode.lock();

                let dst = unsafe { slice::from_raw_parts_mut(addr.as_mut_ptr(), n) };
                let read = inode.read(&mut inode_inner, file_inner.offset, dst, true);

                if let Ok(read) = read {
                    file_inner.offset += read;
                }

                inode.unlock(inode_inner);

                Ok(read? as usize)
            }

            FileType::Device { inode: _, major } => {
                let major = *major;
                drop(file_inner);
                match &DEVICES[major as usize] {
                    Some(dev) => (dev.read)(addr, n),
                    None => err!(SysError::NoEntry),
                }
            }

            FileType::Socket { socket: _ } => {
                // reads from socket should go through recv()
                err!(SysError::BadDescriptor);
            }
        }
    }

    /// Writes to a file.
    pub fn write(&mut self, addr: VA, n: usize) -> syscall::Result<usize> {
        let mut file_inner = FILE_TABLE.inner[self.id].lock();

        ensure!(file_inner.writeable, SysError::BadDescriptor);

        // Only inode arm keeps the file lock (to protect offset).
        // Other arms release it before blocking on write.
        match &mut file_inner.r#type {
            FileType::None => panic!("filewrite"),

            FileType::Pipe { pipe } => {
                let pipe = Arc::clone(pipe);
                drop(file_inner);
                pipe.write(addr, n)
            }

            FileType::Inode { inode } => {
                let inode = inode.clone();

                // write a few block at a time to avoid exceeding the maximum log transaction size,
                // including inode, indirect block, allocation blocks, and 2 block of slop for
                // non-aligned writes.
                let max = ((MAXOPBLOCKS - 1 - 1 - 2) / 2) * BSIZE;
                let mut i = 0;

                while i < n {
                    let n1 = (n - i).min(max);

                    let _op = Operation::begin();
                    let mut inode_inner = inode.lock();

                    if file_inner.append {
                        // we have inode lock here so the offset cannot change by another file
                        // handle while we are appending.
                        file_inner.offset = inode_inner.size;
                    }

                    let src =
                        unsafe { slice::from_raw_parts((addr.as_usize() + i) as *const u8, n1) };
                    let write = inode.write(&mut inode_inner, file_inner.offset, src, true);

                    if let Ok(w) = write {
                        file_inner.offset += w;
                    }

                    inode.unlock(inode_inner);
                    drop(_op);

                    i += write? as usize;
                }

                debug_assert_eq!(i, n);
                Ok(n)
            }

            FileType::Device { inode: _, major } => {
                let major = *major;
                drop(file_inner);
                match &DEVICES[major as usize] {
                    Some(dev) => (dev.write)(addr, n),
                    None => err!(SysError::NoEntry),
                }
            }

            FileType::Socket { socket: _ } => {
                // writes to socket should go through send()
                err!(SysError::BadDescriptor);
            }
        }
    }

    /// Moves the offset into a file and returns the new one.
    pub fn seek(&mut self, offset: isize, whence: Whence) -> syscall::Result<usize> {
        let mut file_inner = FILE_TABLE.inner[self.id].lock();

        match &file_inner.r#type {
            FileType::Inode { inode } => {
                let size = inode.lock().size;

                let base = match whence {
                    Whence::Start => 0,
                    Whence::Current => file_inner.offset,
                    Whence::End => size,
                };

                let new = (base as isize)
                    .checked_add(offset)
                    .ok_or(SysError::InvalidArgument)?;

                if new < 0 || new > size as isize {
                    err!(SysError::InvalidArgument);
                }

                file_inner.offset = new as u32;
                Ok(new as usize)
            }

            _ => err!(SysError::InvalidSeek),
        }
    }

    pub fn ioctl(&self, cmd: usize, arg: usize) -> syscall::Result<usize> {
        let file_inner = FILE_TABLE.inner[self.id].lock();

        match &file_inner.r#type {
            FileType::Device { major, .. } if *major as usize == CONSOLE => {
                Console::ioctl(cmd, arg)
            }
            FileType::Device { .. } => err!(SysError::NotImplemented),

            FileType::Socket { socket } => match cmd {
                Ioctl::SOCKET_GET_PORT => {
                    let SockAddr::Inet { port, .. } = socket.local_addr() else {
                        err!(SysError::InvalidArgument)
                    };
                    Ok(port as usize)
                }

                Ioctl::SOCKET_SET_RECV_TIMEOUT => {
                    socket.set_receive_timeout(ms_to_ticks(arg));
                    Ok(0)
                }

                _ => err!(SysError::NotImplemented),
            },

            _ => err!(SysError::BadDescriptor),
        }
    }
}

/// Flags for [`Syscall::Open`](crate::syscall::Syscall::Open). Combine one access mode
/// (`READ_ONLY`, `WRITE_ONLY` or `READ_WRITE`) with any of the others.
///
/// Unknown bits, or both `WRITE_ONLY` and `READ_WRITE` fail with `InvalidArgument`.
pub struct OpenFlag;

impl OpenFlag {
    // Access mode is defined by lowest 2 bits:
    // 0: read only
    // 1: write only
    // 2: read write
    // 3: invalid
    pub const READ_ONLY: usize = 0x000;
    pub const WRITE_ONLY: usize = 0x001;
    pub const READ_WRITE: usize = 0x002;
    const ACCESS_MODE: usize = Self::WRITE_ONLY | Self::READ_WRITE;

    /// Create a regular file if the path does not exist. An existing file or device is opened
    /// as is; an existing directory fails with `AlreadyExists`.
    pub const CREATE: usize = 0x200;
    /// Truncate a regular file to length 0.
    pub const TRUNCATE: usize = 0x400;
    /// Move the offset to the end of the file before every write.
    pub const APPEND: usize = 0x800;

    /// Every defined bit.
    const ALL: usize = Self::READ_ONLY
        | Self::WRITE_ONLY
        | Self::READ_WRITE
        | Self::CREATE
        | Self::TRUNCATE
        | Self::APPEND;

    /// Validates if `flags` has only known bits and a single access mode.
    pub(crate) fn is_valid(flags: usize) -> bool {
        flags & !Self::ALL == 0 && flags & Self::ACCESS_MODE != Self::ACCESS_MODE
    }
}

/// Where [`Syscall::Seek`](crate::syscall::Syscall::Seek) measures its offset from.
#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whence {
    /// The start of the file.
    Start = 0,
    /// The current offset.
    Current = 1,
    /// The end of the file.
    End = 2,
}

impl TryFrom<usize> for Whence {
    type Error = SysError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Start),
            1 => Ok(Self::Current),
            2 => Ok(Self::End),
            _ => err!(SysError::InvalidArgument),
        }
    }
}

/// Device interface
#[derive(Debug, Clone, Copy)]
pub struct Device {
    pub read: fn(addr: VA, n: usize) -> syscall::Result<usize>,
    pub write: fn(addr: VA, n: usize) -> syscall::Result<usize>,
}

/// Device-specific ioctl commands
pub struct Ioctl;

impl Ioctl {
    const CONSOLE_BASE: usize = 0x100;
    const SOCKET_BASE: usize = 0x200;

    /// 1 enters raw mode, where a read returns each byte as it arrives and Ctrl-D is not end of
    /// file. 0 returns to line mode.
    /// Entering raw mode discards the unfinished line.
    pub const CONSOLE_SET_RAW: usize = Self::CONSOLE_BASE + 1;
    /// Sets the process pid that Ctrl-C kills; 0 clears it.
    /// Fails with `NoProcess` for a pid that was never allocated.
    pub const CONSOLE_SET_FG_PID: usize = Self::CONSOLE_BASE + 2;

    /// Returns the bound port, or the echo identifier of a ping socket.
    /// Fails with `InvalidArgument` on a packet socket.
    pub const SOCKET_GET_PORT: usize = Self::SOCKET_BASE + 1;
    /// Sets how long `Receive` waits before failing with `TimedOut`, in milliseconds.
    /// 0 waits forever.
    pub const SOCKET_SET_RECV_TIMEOUT: usize = Self::SOCKET_BASE + 2;
}

/// Console device major number
pub const CONSOLE: usize = 1;

/// Device table
pub static DEVICES: [Option<Device>; NDEV] = {
    let mut devices = [None; NDEV];
    devices[CONSOLE] = Some(Device {
        read: Console::read,
        write: Console::write,
    });
    devices
};
