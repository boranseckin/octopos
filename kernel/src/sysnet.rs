use alloc::vec;

use crate::file::{FILE_TABLE, File, FileType};
use crate::net::interface::{self, InterfaceId, RawInterface};
use crate::net::route::{self, RawRoute, RouteEntry};
use crate::net::socket::{MAX_SEND, RawSockAddr, SockAddr, Socket, SocketType};
use crate::net::{Ipv4Addr, Ipv4Cidr};
use crate::proc::{self, copy_from_user, copy_struct_from_user, copy_struct_to_user};
use crate::syscall::{Result, SysError, SyscallArgs};
use crate::sysfile::fd_alloc;

/// Returns the socket behind `file`, or `InvalidArgument` if it is not a socket.
/// The file lock is released on return, so callers may block on the socket.
fn file_socket(file: &File) -> Result<Socket> {
    let inner = FILE_TABLE.inner[file.id].lock();
    let FileType::Socket { socket } = &inner.r#type else {
        err!(SysError::InvalidArgument)
    };
    Ok(socket.clone())
}

/// Implements [Syscall::Socket](crate::syscall::Syscall::Socket).
pub fn sys_socket(args: &SyscallArgs) -> Result<usize> {
    let Ok(socket_type) = usize::try_from(args.get_int(0)) else {
        err!(SysError::InvalidArgument)
    };

    let socket_type = SocketType::try_from(socket_type)?;

    let raw_addr_va = args.get_addr(1);
    let raw_addr: RawSockAddr = copy_struct_from_user(raw_addr_va)?;
    let addr = SockAddr::try_from(raw_addr)?;

    let socket = match socket_type {
        SocketType::Udp => {
            let SockAddr::Inet {
                ip,
                port,
                interface,
            } = addr
            else {
                err!(SysError::InvalidArgument);
            };
            Socket::open_udp(ip, port, interface)?
        }

        SocketType::Ping => {
            let SockAddr::Inet { port, .. } = addr else {
                err!(SysError::InvalidArgument);
            };
            Socket::open_ping(port)?
        }

        SocketType::Packet => {
            let SockAddr::Link {
                interface,
                ether_type,
                mac: _,
            } = addr
            else {
                err!(SysError::InvalidArgument)
            };
            Socket::open_packet(interface, ether_type)?
        }
    };

    // allocate a file structure and a file descriptor
    let (fd, file) = match File::alloc() {
        Ok(mut file) => match fd_alloc(file.clone()) {
            Ok(fd) => (fd, file),
            Err(e) => {
                file.close();
                socket.close();
                err!(e)
            }
        },
        Err(e) => {
            socket.close();
            err!(e)
        }
    };

    // set file type; writeable/readable stays as false.
    let mut inner = FILE_TABLE.inner[file.id].lock();
    inner.r#type = FileType::Socket { socket };

    Ok(fd)
}

/// Implements [Syscall::Send](crate::syscall::Syscall::Send).
pub fn sys_send(args: &SyscallArgs) -> Result<usize> {
    let (_, file) = args.get_file(0)?;
    let buf_addr = args.get_addr(1);
    let buf_len = args.get_int(2) as usize;

    ensure!(buf_len <= MAX_SEND, SysError::MessageTooLarge);

    let socket = file_socket(&file)?;

    let raw_addr_va = args.get_addr(3);
    let raw_addr: RawSockAddr = copy_struct_from_user(raw_addr_va)?;
    let addr = SockAddr::try_from(raw_addr)?;

    // allocation is capped at MAX_SEND length by the ensure
    let mut payload = vec![0u8; buf_len];
    copy_from_user(buf_addr, &mut payload)?;

    socket.send(addr, &payload)?;

    Ok(buf_len)
}

/// Implements [Syscall::Receive](crate::syscall::Syscall::Receive).
pub fn sys_receive(args: &SyscallArgs) -> Result<usize> {
    let (_, file) = args.get_file(0)?;
    let buf_addr = args.get_addr(1);
    let buf_len = args.get_int(2) as usize;
    let src_addr_ptr = args.get_addr(3);

    let socket = file_socket(&file)?;

    let (addr, received) = socket.receive()?;
    let recv_len = received.len();
    let copy_len = recv_len.min(buf_len);
    let raw_addr = RawSockAddr::from(addr);

    proc::copy_struct_to_user(&raw_addr, src_addr_ptr)?;
    proc::copy_to_user(&received[..copy_len], buf_addr)?;

    Ok(recv_len)
}

/// Operations of [`Syscall::Interface`](crate::syscall::Syscall::Interface).
#[repr(usize)]
pub enum InterfaceOp {
    /// Writes the interface at index `a2` into `a1`. Indices start at 0 and are contiguous;
    /// iterate until `NoEntry`. The table may change between calls, so a listing can skip or
    /// repeat an entry.
    Get = 1,

    /// Sets the IPv4 address of interface `id` to `addr`/`prefix_len`, read from `a1`. The
    /// kernel replaces its own routes for the interface. An `addr` of 0.0.0.0 clears the address
    /// and removes every route on the interface.
    SetIpv4 = 2,
}

impl TryFrom<usize> for InterfaceOp {
    type Error = SysError;

    fn try_from(value: usize) -> core::result::Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Get),
            2 => Ok(Self::SetIpv4),
            _ => Err(SysError::InvalidArgument),
        }
    }
}

/// Implements [Syscall::Interface](crate::syscall::Syscall::Interface).
pub fn sys_interface(args: &SyscallArgs) -> Result<usize> {
    let op = InterfaceOp::try_from(args.get_int(0) as usize)?;
    let raw_interface_va = args.get_addr(1);

    match op {
        InterfaceOp::Get => {
            let index = args.get_int(2) as usize;

            let Some(interface) = interface::interface_at(index) else {
                err!(SysError::NoEntry);
            };

            let raw_interface = RawInterface::from(interface);

            copy_struct_to_user(&raw_interface, raw_interface_va)?;
        }

        InterfaceOp::SetIpv4 => {
            let raw_interface: RawInterface = copy_struct_from_user(raw_interface_va)?;

            let addr = Ipv4Addr::from(raw_interface.addr);
            let ipv4 = (addr != Ipv4Addr::UNSPECIFIED).then_some(Ipv4Cidr {
                addr,
                prefix_len: raw_interface.prefix_len,
            });

            interface::set_interface_ipv4(InterfaceId(raw_interface.id), ipv4)?;
        }
    }

    Ok(0)
}

/// Operations of [`Syscall::Route`](crate::syscall::Syscall::Route).
///
/// A route's key is its destination, prefix length, gateway and interface. In [`RawRoute`], a
/// `gateway` or `pref_src` of 0.0.0.0 means none. User space owns `Dhcp` and `Static` routes; the
/// kernel owns the others and updates them when interface addresses change.
#[repr(usize)]
pub enum RouteOp {
    /// Writes the route at index `a2` into `a1`. Indices start at 0, are contiguous and follow
    /// priority, highest first; iterate until `NoEntry`. The table may change between calls, so a
    /// listing can skip or repeat an entry.
    Get = 1,

    /// Adds the route read from `a1`. With [`RouteFlag::ROUTE_REPLACE`] in `a2`, a route with the
    /// same key is overwritten instead of failing with `AlreadyExists`. Adding a kernel-owned or
    /// non-unicast route fails with `NotPermitted`.
    Add = 2,

    /// Removes the user-owned route with the same key as the one read from `a1`. Other routes on
    /// the interface that `Add` would now reject are removed too.
    Remove = 3,
}

impl TryFrom<usize> for RouteOp {
    type Error = SysError;

    fn try_from(value: usize) -> core::result::Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Get),
            2 => Ok(Self::Add),
            3 => Ok(Self::Remove),
            _ => Err(SysError::InvalidArgument),
        }
    }
}

/// Flags for [`RouteOp::Add`].
pub struct RouteFlag;

impl RouteFlag {
    /// Overwrite an existing route with the same key.
    pub const ROUTE_REPLACE: usize = 1;

    const ALL: usize = Self::ROUTE_REPLACE;
}

/// Implements [Syscall::Route](crate::syscall::Syscall::Route).
pub fn sys_route(args: &SyscallArgs) -> Result<usize> {
    let op = RouteOp::try_from(args.get_int(0) as usize)?;
    let raw_route_va = args.get_addr(1);

    match op {
        RouteOp::Get => {
            let index = args.get_int(2) as usize;

            let route = route::route_at(index).ok_or(SysError::NoEntry)?;
            let raw_route = RawRoute::from(route);

            copy_struct_to_user(&raw_route, raw_route_va)?;

            Ok(0)
        }

        RouteOp::Add => {
            let flags = args.get_int(2) as usize;
            ensure!(flags & !RouteFlag::ALL == 0, SysError::InvalidArgument);
            let replace = flags & RouteFlag::ROUTE_REPLACE != 0;

            let raw_route: RawRoute = copy_struct_from_user(raw_route_va)?;
            let route = RouteEntry::try_from(raw_route)?;

            route::add_route(route, replace)?;

            Ok(0)
        }

        RouteOp::Remove => {
            let raw_route: RawRoute = copy_struct_from_user(raw_route_va)?;
            let route = RouteEntry::try_from(raw_route)?;

            route::remove_route(&route)?;

            Ok(0)
        }
    }
}
