use core::fmt::Display;

use alloc::string::String;

use crate::error::{Expected, Traced};
use crate::exec::ExecError;
use crate::file::File;
use crate::fs::FsError;
use crate::net::NetError;
use crate::param::NOFILE;
use crate::proc::{Proc, ProcError, TrapFrame, current_proc, current_proc_and_data_mut};
use crate::sysfile::*;
use crate::sysnet::*;
use crate::sysproc::*;
use crate::vm::{VA, VmError};

/// System calls.
#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syscall {
    /// Creates a child process with a copy of the caller's memory and open files.
    ///
    /// Returns the child's pid in the parent and 0 in the child.
    Fork = 1,

    /// Terminates the calling process.
    ///
    /// - `a0`: `u8`, the exit code; higher bits are dropped.
    ///
    /// Does not return. The parent reads the code with [`Wait`](Self::Wait).
    Exit = 2,

    /// Waits for a child process to exit and reaps it.
    ///
    /// - `a0`: `*mut u32`, where the child's [`ExitStatus`](crate::proc::ExitStatus) is written,
    ///   or null to discard it.
    ///
    /// Returns the child's pid. Blocks until a child exits; fails with `NoChildren` if the caller
    /// has none.
    Wait = 3,

    /// Creates a pipe.
    ///
    /// - `a0`: `*mut [usize; 2]`, where the read and write descriptors are written, in that
    ///   order.
    ///
    /// Returns 0. Writing to a pipe whose read ends are all closed kills the writer with
    /// [`KillCause::BrokenPipe`](crate::proc::KillCause::BrokenPipe).
    Pipe = 4,

    /// Reads from a file descriptor at its offset, which then advances.
    ///
    /// - `a0`: `usize`, the file descriptor.
    /// - `a1`: `*mut u8`, the buffer.
    /// - `a2`: `usize`, the number of bytes to read.
    ///
    /// Returns the number of bytes read, 0 at end of file. A pipe or the console blocks until data
    /// arrives. Fails with `BadDescriptor` if the descriptor was not opened for reading, or is a
    /// socket (use [`Receive`](Self::Receive)).
    Read = 5,

    /// Kills a process, which exits on its next return to user space.
    ///
    /// - `a0`: `usize`, the pid.
    /// - `a1`: `u8`, the [`KillCause`](crate::proc::KillCause) reported by `Wait`.
    ///
    /// Returns 0. Only the first cause recorded counts; killing a process again succeeds without
    /// changing it. Kernel threads cannot be killed (`NotPermitted`).
    Kill = 6,

    /// Replaces the calling process's program with the executable at a path.
    ///
    /// - `a0`: `*const u8`, the path.
    /// - `a1`: `*const *const u8`, the arguments: a null-terminated array of at most
    ///   [`MAXARG`](crate::param::MAXARG) string pointers, including the null.
    ///
    /// Does not return on success; the new program starts with the argument count in `a0` and the
    /// argument array in `a1`.
    Exec = 7,

    /// Reads the metadata of an open file or device.
    ///
    /// - `a0`: `usize`, the file descriptor.
    /// - `a1`: [`*mut Stat`](crate::fs::Stat), where the metadata is written.
    ///
    /// Returns 0. Fails with `BadDescriptor` on pipes and sockets.
    Fstat = 8,

    /// Changes the calling process's working directory.
    ///
    /// - `a0`: `*const u8`, the path of the directory.
    ///
    /// Returns 0.
    Chdir = 9,

    /// Duplicates a file descriptor. Both descriptors share one open file and its offset.
    ///
    /// - `a0`: `usize`, the file descriptor.
    ///
    /// Returns the new descriptor, the lowest free one.
    Dup = 10,

    /// Returns the calling process's pid.
    Getpid = 11,

    /// Grows or shrinks the calling process's heap.
    ///
    /// - `a0`: `isize`, the change in bytes.
    /// - `a1`: `usize`, flags: bit 0 allocates the new pages immediately. Other bits must be 0.
    ///
    /// Returns the previous end of the heap. Fails with `OutOfMemory` if the heap would exceed the
    /// address space or eager growth runs out of free pages, or `InvalidArgument` if the size would
    /// be negative.
    ///
    /// Growth is lazy by default: pages are allocated when first touched. Success therefore does
    /// not reserve any memory, and a process that touches a page when none is left is killed with
    /// a fault.
    Grow = 12,

    /// Sleeps for at least a number of milliseconds.
    ///
    /// - `a0`: `usize`, the duration in milliseconds, rounded up to whole clock ticks.
    ///
    /// Returns 0.
    Sleep = 13,

    /// Returns the elapsed time since boot in nanoseconds.
    Uptime = 14,

    /// Opens a file or device.
    ///
    /// - `a0`: `*const u8`, the path.
    /// - `a1`: `usize`, [`OpenFlag`](crate::file::OpenFlag) bits.
    ///
    /// Returns the new descriptor, the lowest free one. A directory can only be opened read-only;
    /// otherwise it fails with `IsDirectory`.
    Open = 15,

    /// Writes to a file descriptor at its offset, which then advances.
    ///
    /// - `a0`: `usize`, the file descriptor.
    /// - `a1`: `*const u8`, the data.
    /// - `a2`: `usize`, the number of bytes to write.
    ///
    /// Returns the number of bytes written; a file is written whole or the call fails. Fails with
    /// `BadDescriptor` if the descriptor was not opened for writing, or is a socket (use
    /// [`Send`](Self::Send)).
    Write = 16,

    /// Creates a device file.
    ///
    /// - `a0`: `*const u8`, the path.
    /// - `a1`: `u16`, the major device number, such as [`CONSOLE`](crate::file::CONSOLE).
    /// - `a2`: `u16`, the minor device number.
    ///
    /// Returns 0.
    Mknod = 17,

    /// Removes a directory entry. The inode is freed once it has no links and no open files.
    ///
    /// - `a0`: `*const u8`, the path.
    ///
    /// Returns 0. A directory must be empty; `.` and `..` cannot be removed (`InvalidArgument`).
    Unlink = 18,

    /// Creates a new name for an existing file.
    ///
    /// - `a0`: `*const u8`, the existing path.
    /// - `a1`: `*const u8`, the new path, on the same device.
    ///
    /// Returns 0. Directories cannot be linked (`NotPermitted`).
    Link = 19,

    /// Creates a directory.
    ///
    /// - `a0`: `*const u8`, the path.
    ///
    /// Returns 0.
    Mkdir = 20,

    /// Closes a file descriptor. The open file is released when its last descriptor closes.
    ///
    /// - `a0`: `usize`, the file descriptor.
    ///
    /// Returns 0.
    Close = 21,

    /// Powers off the machine. QEMU exits with status `a0`.
    ///
    /// - `a0`: `u32`, the exit status, of which only the low 16 bits are used. 0 means success.
    ///
    /// Does not return.
    Poweroff = 22,

    /// Sends a device-specific command to a file descriptor.
    ///
    /// - `a0`: `usize`, the file descriptor of the console or a socket.
    /// - `a1`: `usize`, the [`Ioctl`](crate::file::Ioctl) command.
    /// - `a2`: `usize`, the command's argument.
    ///
    /// Returns the command's result. Fails with `NotImplemented` for a command the device does not
    /// support.
    Ioctl = 23,

    /// Opens a socket bound to a local address.
    ///
    /// - `a0`: [`SocketType`](crate::net::socket::SocketType), the socket type.
    /// - `a1`: [`*const RawSockAddr`](crate::net::socket::RawSockAddr), the local address; port 0
    ///   picks an ephemeral port.
    ///
    /// Returns the new file descriptor. Fails with `AddressInUse` if the port is bound or no
    /// ephemeral port is free.
    Socket = 24,

    /// Sends one packet on a socket.
    ///
    /// - `a0`: `usize`, the socket's file descriptor.
    /// - `a1`: `*const u8`, the payload; its format and size limit depend on the
    ///   [`SocketType`](crate::net::socket::SocketType).
    /// - `a2`: `usize`, the payload length in bytes.
    /// - `a3`: [`*const RawSockAddr`](crate::net::socket::RawSockAddr), the destination address.
    ///
    /// Returns `a2`; a packet is sent whole or not at all.
    Send = 25,

    /// Receives one packet from a socket, blocking until one arrives.
    ///
    /// - `a0`: `usize`, the socket's file descriptor.
    /// - `a1`: `*mut u8`, the buffer for the payload.
    /// - `a2`: `usize`, the buffer's capacity in bytes.
    /// - `a3`: [`*mut RawSockAddr`](crate::net::socket::RawSockAddr), where the source address
    ///   is written.
    ///
    /// Returns the packet's full length; a value greater than `a2` means it was truncated. Fails
    /// with `TimedOut` if a receive timeout is set
    /// ([`SOCKET_SET_RECV_TIMEOUT`](crate::file::Ioctl::SOCKET_SET_RECV_TIMEOUT)) and expires.
    Receive = 26,

    /// Fills a buffer with random bytes. The generator is not cryptographically secure.
    ///
    /// - `a0`: `*mut u8`, the buffer.
    /// - `a1`: `usize`, the number of bytes.
    ///
    /// Returns 0.
    Random = 27,

    /// Reads or configures a network interface.
    ///
    /// - `a0`: [`InterfaceOp`], the operation.
    /// - `a1`: [`*mut RawInterface`](crate::net::interface::RawInterface), read or written
    ///   depending on the operation.
    /// - `a2`: `usize`, an operation-specific argument.
    ///
    /// Returns 0.
    Interface = 28,

    /// Reads or modifies the routing table.
    ///
    /// - `a0`: [`RouteOp`], the operation.
    /// - `a1`: [`*mut RawRoute`](crate::net::route::RawRoute), read or written depending on the
    ///   operation.
    /// - `a2`: `usize`, an operation-specific argument.
    ///
    /// Returns 0.
    Route = 29,

    /// Reboots the machine.
    ///
    /// Does not return.
    Reboot = 30,

    /// Reads the process table.
    ///
    /// - `a0`: [`ProcOp`], the operation.
    /// - `a1`: [`*mut RawProc`](crate::proc::RawProc), read or written depending on the
    ///   operation.
    /// - `a2`: `usize`, an operation-specific argument.
    ///
    /// Returns 0.
    Proc = 31,

    /// Moves the offset of an open file.
    ///
    /// - `a0`: `usize`, the file descriptor.
    /// - `a1`: `isize`, the offset, relative to `a2`.
    /// - `a2`: [`Whence`](crate::file::Whence), where `a1` is measured from.
    ///
    /// Returns the new offset. Only regular files and directories can seek; others fail with
    /// `InvalidSeek`. The offset cannot move past the end of the file (`InvalidArgument`).
    Seek = 32,

    /// Renames a file or directory, replacing any existing target.
    ///
    /// - `a0`: `*const u8`, the existing path.
    /// - `a1`: `*const u8`, the new path, on the same device.
    ///
    /// Returns 0. A directory can only replace an empty directory (`NotDirectory`, `NotEmpty`),
    /// and a file cannot replace a directory (`IsDirectory`). If both paths name the same inode,
    /// nothing changes. `.` and `..` cannot be renamed or replaced (`InvalidArgument`).
    Rename = 33,

    /// Returns the wall time in nanoseconds since 1970 (UTC).
    Time = 34,

    /// Sets the wall time returned by [`Time`](Syscall::Time).
    ///
    /// - `a0`: `u64`, the time in nanoseconds since 1970 (UTC).
    ///
    /// Returns 0. Fails with `InvalidArgument` if the time is before the current uptime or too far
    /// in the future.
    SetTime = 35,
}

impl TryFrom<usize> for Syscall {
    type Error = SysError;

    fn try_from(value: usize) -> core::result::Result<Self, Self::Error> {
        match value {
            1 => Ok(Syscall::Fork),
            2 => Ok(Syscall::Exit),
            3 => Ok(Syscall::Wait),
            4 => Ok(Syscall::Pipe),
            5 => Ok(Syscall::Read),
            6 => Ok(Syscall::Kill),
            7 => Ok(Syscall::Exec),
            8 => Ok(Syscall::Fstat),
            9 => Ok(Syscall::Chdir),
            10 => Ok(Syscall::Dup),
            11 => Ok(Syscall::Getpid),
            12 => Ok(Syscall::Grow),
            13 => Ok(Syscall::Sleep),
            14 => Ok(Syscall::Uptime),
            15 => Ok(Syscall::Open),
            16 => Ok(Syscall::Write),
            17 => Ok(Syscall::Mknod),
            18 => Ok(Syscall::Unlink),
            19 => Ok(Syscall::Link),
            20 => Ok(Syscall::Mkdir),
            21 => Ok(Syscall::Close),
            22 => Ok(Syscall::Poweroff),
            23 => Ok(Syscall::Ioctl),
            24 => Ok(Syscall::Socket),
            25 => Ok(Syscall::Send),
            26 => Ok(Syscall::Receive),
            27 => Ok(Syscall::Random),
            28 => Ok(Syscall::Interface),
            29 => Ok(Syscall::Route),
            30 => Ok(Syscall::Reboot),
            31 => Ok(Syscall::Proc),
            32 => Ok(Syscall::Seek),
            33 => Ok(Syscall::Rename),
            34 => Ok(Syscall::Time),
            35 => Ok(Syscall::SetTime),
            _ => Err(SysError::NotImplemented),
        }
    }
}

/// Handle a system call.
///
/// # Safety
/// Called from `usertrap` in `trap.rs`.
#[unsafe(no_mangle)]
pub unsafe fn syscall(trapframe: &mut TrapFrame) {
    let proc = current_proc();
    let args = SyscallArgs::new(trapframe, proc);

    let result = match Syscall::try_from(trapframe.a7) {
        Ok(syscall) => match syscall {
            Syscall::Fork => sys_fork(&args),
            Syscall::Exit => sys_exit(&args),
            Syscall::Wait => sys_wait(&args),
            Syscall::Pipe => sys_pipe(&args),
            Syscall::Read => sys_read(&args),
            Syscall::Kill => sys_kill(&args),
            Syscall::Exec => sys_exec(&args),
            Syscall::Fstat => sys_fstat(&args),
            Syscall::Chdir => sys_chdir(&args),
            Syscall::Dup => sys_dup(&args),
            Syscall::Getpid => sys_getpid(&args),
            Syscall::Grow => sys_grow(&args),
            Syscall::Sleep => sys_sleep(&args),
            Syscall::Uptime => sys_uptime(&args),
            Syscall::Open => sys_open(&args),
            Syscall::Write => sys_write(&args),
            Syscall::Mknod => sys_mknod(&args),
            Syscall::Unlink => sys_unlink(&args),
            Syscall::Link => sys_link(&args),
            Syscall::Mkdir => sys_mkdir(&args),
            Syscall::Close => sys_close(&args),
            Syscall::Poweroff => sys_poweroff(&args),
            Syscall::Ioctl => sys_ioctl(&args),
            Syscall::Socket => sys_socket(&args),
            Syscall::Send => sys_send(&args),
            Syscall::Receive => sys_receive(&args),
            Syscall::Random => sys_random(&args),
            Syscall::Interface => sys_interface(&args),
            Syscall::Route => sys_route(&args),
            Syscall::Reboot => sys_reboot(&args),
            Syscall::Proc => sys_proc(&args),
            Syscall::Seek => sys_seek(&args),
            Syscall::Rename => sys_rename(&args),
            Syscall::Time => sys_time(&args),
            Syscall::SetTime => sys_set_time(&args),
        },
        Err(e) => Err(Traced::from(e)),
    };

    trapframe.a0 = match result {
        Ok(v) => v,
        Err(error) => {
            let (pid, name) = {
                let inner = proc.inner.lock();
                (inner.pid, inner.name)
            };
            report!(
                error,
                "syscall {} from proc {} ({})",
                trapframe.a7,
                pid,
                name
            );
            (-(error.as_code() as isize)) as usize
        }
    };
}

/// Syscall error codes using POSIX-standard numeric values.
///
/// Kernel encodes `-(error_code as isize)` in the return register (`a0`).
/// User space decodes negative values back into `SysError` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum SysError {
    NotPermitted = 1,
    NoEntry = 2,
    NoProcess = 3,
    Interrupted = 4,
    IoError = 5,
    InvalidExecutable = 8,
    BadDescriptor = 9,
    NoChildren = 10,
    ResourceUnavailable = 11,
    OutOfMemory = 12,
    BadAddress = 14,
    AlreadyExists = 17,
    CrossDeviceLink = 18,
    NoDevice = 19,
    NotDirectory = 20,
    IsDirectory = 21,
    InvalidArgument = 22,
    FileTableFull = 23,
    TooManyFiles = 24,
    NoSpace = 28,
    InvalidSeek = 29,
    TooManyLinks = 31,
    BrokenPipe = 32,
    NameTooLong = 36,
    NotImplemented = 38,
    NotEmpty = 39,
    MessageTooLarge = 90,
    AddressInUse = 98,
    AddressUnavailable = 99,
    NetworkDown = 100,
    NetworkUnreachable = 101,
    NoBufferSpace = 105,
    TimedOut = 110,
}

pub type Result<T> = core::result::Result<T, Traced<SysError>>;

impl Expected for SysError {
    fn is_expected(&self) -> bool {
        matches!(
            self,
            Self::TimedOut
                | Self::Interrupted
                | Self::NoEntry
                | Self::AlreadyExists
                | Self::NetworkUnreachable
                | Self::AddressInUse
                | Self::AddressUnavailable
                | Self::NoDevice
                | Self::BrokenPipe
        )
    }
}

impl SysError {
    /// Returns the error code for this error.
    pub fn as_code(self) -> u16 {
        self as u16
    }

    /// Decodes an error code into a `SysError` variant.
    pub fn from_code(code: u16) -> Self {
        match code {
            1 => Self::NotPermitted,
            2 => Self::NoEntry,
            3 => Self::NoProcess,
            4 => Self::Interrupted,
            5 => Self::IoError,
            8 => Self::InvalidExecutable,
            9 => Self::BadDescriptor,
            10 => Self::NoChildren,
            11 => Self::ResourceUnavailable,
            12 => Self::OutOfMemory,
            14 => Self::BadAddress,
            17 => Self::AlreadyExists,
            18 => Self::CrossDeviceLink,
            19 => Self::NoDevice,
            20 => Self::NotDirectory,
            21 => Self::IsDirectory,
            22 => Self::InvalidArgument,
            23 => Self::FileTableFull,
            24 => Self::TooManyFiles,
            28 => Self::NoSpace,
            29 => Self::InvalidSeek,
            31 => Self::TooManyLinks,
            32 => Self::BrokenPipe,
            36 => Self::NameTooLong,
            38 => Self::NotImplemented,
            39 => Self::NotEmpty,
            90 => Self::MessageTooLarge,
            98 => Self::AddressInUse,
            99 => Self::AddressUnavailable,
            100 => Self::NetworkDown,
            101 => Self::NetworkUnreachable,
            105 => Self::NoBufferSpace,
            110 => Self::TimedOut,
            _ => Self::InvalidArgument,
        }
    }
}

impl Display for SysError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SysError::NotPermitted => write!(f, "operation not permitted"),
            SysError::NoEntry => write!(f, "no such entry"),
            SysError::NoProcess => write!(f, "no such process"),
            SysError::Interrupted => write!(f, "interrupted"),
            SysError::IoError => write!(f, "input/output error"),
            SysError::InvalidExecutable => write!(f, "exec format error"),
            SysError::BadDescriptor => write!(f, "bad file descriptor"),
            SysError::NoChildren => write!(f, "no child processes"),
            SysError::ResourceUnavailable => write!(f, "resource temporarily unavailable"),
            SysError::OutOfMemory => write!(f, "cannot allocate memory"),
            SysError::BadAddress => write!(f, "bad address"),
            SysError::AlreadyExists => write!(f, "file exists"),
            SysError::CrossDeviceLink => write!(f, "cross-device link"),
            SysError::NotDirectory => write!(f, "not a directory"),
            SysError::IsDirectory => write!(f, "is a directory"),
            SysError::InvalidArgument => write!(f, "invalid argument"),
            SysError::FileTableFull => write!(f, "too many open files in system"),
            SysError::TooManyFiles => write!(f, "too many open files"),
            SysError::NoSpace => write!(f, "no space left on device"),
            SysError::InvalidSeek => write!(f, "invalid seek"),
            SysError::TooManyLinks => write!(f, "too many links"),
            SysError::BrokenPipe => write!(f, "broken pipe"),
            SysError::NameTooLong => write!(f, "file name too long"),
            SysError::NotImplemented => write!(f, "function not implemented"),
            SysError::NotEmpty => write!(f, "directory not empty"),
            SysError::MessageTooLarge => write!(f, "message too large"),
            SysError::NetworkUnreachable => write!(f, "network unreachable"),
            SysError::TimedOut => write!(f, "timed out"),
            SysError::NoDevice => write!(f, "no such device"),
            SysError::AddressInUse => write!(f, "address already in use"),
            SysError::AddressUnavailable => write!(f, "address not available"),
            SysError::NetworkDown => write!(f, "network is down"),
            SysError::NoBufferSpace => write!(f, "no buffer space available"),
        }
    }
}

impl From<VmError> for SysError {
    fn from(value: VmError) -> Self {
        match value {
            VmError::InvalidAddress | VmError::InvalidPage | VmError::InvalidPte => {
                Self::BadAddress
            }
            VmError::Alloc => Self::OutOfMemory,
            VmError::Fs(e) => e.into(),
        }
    }
}

traced_from!(VmError => SysError);

impl From<ProcError> for SysError {
    fn from(e: ProcError) -> Self {
        match e {
            ProcError::OutOfProc => SysError::ResourceUnavailable,
            ProcError::Vm(e) => e.into(),
            ProcError::Sys(e) => e,
        }
    }
}

traced_from!(ProcError => SysError);

impl From<FsError> for SysError {
    fn from(value: FsError) -> Self {
        match value {
            FsError::OutOfBlock | FsError::OutOfInode => SysError::NoSpace,
            FsError::OutOfFile | FsError::OutOfPipe => SysError::FileTableFull,
            FsError::OutOfRange => SysError::InvalidArgument,
            FsError::Read | FsError::Write => SysError::IoError,
            FsError::Resolve => SysError::NoEntry,
            FsError::Copy => SysError::BadAddress,
            FsError::Exists => SysError::AlreadyExists,
            FsError::NameTooLong => SysError::NameTooLong,
        }
    }
}

traced_from!(FsError => SysError);

impl From<NetError> for SysError {
    fn from(value: NetError) -> Self {
        match value {
            NetError::NotConfigured => SysError::NetworkDown,
            NetError::QueueFull => SysError::NoBufferSpace,
            NetError::TableFull => SysError::FileTableFull,
            NetError::OutOfSocket => SysError::AddressInUse,
            NetError::PortInUse => SysError::AddressInUse,
            NetError::BadSocket => SysError::BadDescriptor,
            NetError::InvalidAddress => SysError::InvalidArgument,
            NetError::MalformedPacket => SysError::InvalidArgument,
            NetError::TransmitFailed => SysError::IoError,
            NetError::Interrupted => SysError::Interrupted,
            NetError::NetworkUnreachable => SysError::NetworkUnreachable,
            NetError::RouteNotFound => SysError::NoEntry,
            NetError::PacketTooLarge => SysError::MessageTooLarge,
            NetError::OutOfMemory => SysError::OutOfMemory,
            NetError::InterfaceNotFound => SysError::NoDevice,
            NetError::ChecksumFailed => SysError::InvalidArgument,
            NetError::TimedOut => SysError::TimedOut,
            NetError::RouteExists => SysError::AlreadyExists,
            NetError::GatewayUnreachable => SysError::NetworkUnreachable,
            NetError::NotPermitted => SysError::NotPermitted,
            NetError::AddressUnavailable => SysError::AddressUnavailable,
            NetError::InvalidSocketType => SysError::InvalidArgument,
        }
    }
}

traced_from!(NetError => SysError);

impl From<ExecError> for SysError {
    fn from(value: ExecError) -> Self {
        match value {
            ExecError::Elf | ExecError::Header => SysError::InvalidExecutable,
            ExecError::TooManyArgs => SysError::InvalidArgument,
            ExecError::Fs(e) => e.into(),
            ExecError::Vm(e) => e.into(),
        }
    }
}

traced_from!(ExecError => SysError);

/// Wrapper for extracting typed syscall arguments from trapframe.
pub struct SyscallArgs<'a> {
    trapframe: &'a TrapFrame,
    proc: &'static Proc,
}

impl<'a> SyscallArgs<'a> {
    /// Creates a new SyscallArgs
    fn new(trapframe: &'a TrapFrame, proc: &'static Proc) -> Self {
        Self { trapframe, proc }
    }

    pub fn proc(&self) -> &Proc {
        self.proc
    }

    /// Returns the argument at the given index as a usize.
    pub fn get_raw(&self, index: usize) -> usize {
        match index {
            0 => self.trapframe.a0,
            1 => self.trapframe.a1,
            2 => self.trapframe.a2,
            3 => self.trapframe.a3,
            4 => self.trapframe.a4,
            5 => self.trapframe.a5,
            _ => panic!("invalid syscall argument index {}", index),
        }
    }

    /// Returns the argument at the given index as an isize.
    pub fn get_int(&self, index: usize) -> isize {
        self.get_raw(index) as isize
    }

    /// Returns the argument at the given index as a virtual address.
    ///
    /// Does not check for legality, since `copyin`/`copyout` will do that.
    pub fn get_addr(&self, index: usize) -> VA {
        VA::from(self.get_raw(index))
    }

    /// Fetch the nth word-sized system call argument as a file descriptor and return both the
    /// descriptor and the corresponding `File`.
    pub fn get_file(&self, index: usize) -> Result<(usize, File)> {
        let fd: usize = self
            .get_int(index)
            .try_into()
            .or(Err(SysError::BadDescriptor))?;

        if fd >= NOFILE {
            err!(SysError::BadDescriptor);
        }

        if let Some(file) = &current_proc().data().open_files[fd] {
            return Ok((fd, file.clone()));
        }

        err!(SysError::BadDescriptor);
    }

    /// Fetches a null-terminated string from user space.
    pub fn fetch_string(&self, addr: VA, max: usize) -> Result<String> {
        let (_proc, data) = current_proc_and_data_mut();

        let mut result = String::with_capacity(max);

        let mut buf = [0u8; 1];
        for i in 0..max {
            data.pagetable_mut()
                .copy_from(VA::from(addr.as_usize() + i), &mut buf)?;

            if buf[0] == 0 {
                return Ok(result);
            }

            result.push(buf[0] as char);
        }

        Ok(result)
    }
}
