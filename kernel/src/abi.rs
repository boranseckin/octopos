//! The interface between the kernel and user space.
//!
//! Everything a user program shares with the kernel is exposed from this module.
//!
//! The ABI is not frozen. User binaries must be built from the same tree as the kernel they run on.
//!
//! # Calling convention
//!
//! A program traps into the kernel with `ecall`:
//! - `a7`: the [`Syscall`] number.
//! - `a0`-`a5`: up to six word-sized arguments, documented per syscall.
//!
//! The kernel returns a single word in `a0`:
//! - A non-negative value is the syscall's result.
//! - A negative value is the negated code of a [`SysError`].
//!
//! An unknown syscall number fails with `NotImplemented`.
//!
//! Multiplexed syscalls (`Interface`, `Route`, `Proc`) take an operation in `a0` and document each
//! operation on its enum ([`InterfaceOp`], [`RouteOp`], [`ProcOp`]).
//!
//! # Common arguments
//!
//! These rules apply to every syscall, so only documented here once:
//! - **Pointers** are user virtual addresses. A pointer the kernel cannot read or write fails with
//!   `BadAddress`. Wire structs are copied whole, so the entire struct must be mapped.
//! - **File descriptors** index the calling process's file table. A negative descriptor, one at or
//!   above [`NOFILE`], or a closed slot fails with `BadDescriptor`.
//! - **Strings** such as paths are null-terminated and at most [`MAXPATH`] bytes long.
//!
//! # Blocking
//!
//! A syscall that sleeps returns `Interrupted` if the process is killed while it waits.
//! The process exits on its way back to user space, so a program normally never observes this
//! error.

pub use crate::file::{CONSOLE, Ioctl, OpenFlag, Whence};
pub use crate::fs::{DIRSIZE, Directory, InodeType, Stat};
pub use crate::net::eth::{EtherType, EthernetHeader, MAX_FRAME};
pub use crate::net::icmp::MAX_ICMP_PAYLOAD;
pub use crate::net::interface::{InterfaceFlag, InterfaceId, RawInterface};
pub use crate::net::ipv4::{Ipv4Header, Ipv4Proto};
pub use crate::net::route::{RawRoute, RouteEntry, RouteKind, RouteOwner};
pub use crate::net::socket::{RawSockAddr, SockAddr, SocketType};
pub use crate::net::udp::{MAX_UDP_PAYLOAD, UdpHeader};
pub use crate::net::{Be, Ipv4Addr, Ipv4Cidr, MacAddr, NetworkHeader};
pub use crate::param::{MAX_PROC_NAME, MAXARG, MAXPATH, NOFILE, TICKS_PER_SEC};
pub use crate::proc::{ExitStatus, KillCause, ProcName, ProcState, RawProc};
pub use crate::syscall::{SysError, Syscall};
pub use crate::sysnet::{InterfaceOp, RouteFlag, RouteOp};
pub use crate::sysproc::ProcOp;
