#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::io::{Ioctl, ioctl};
use user::net::{InterfaceId, MacAddr, Socket, SocketType, loopback};
use user::process::uptime;

const ETH_HEADER_SIZE: usize = 14;
const ETH_MAX_FRAME: usize = 1514;
const ETHERTYPE_IPV4: u16 = 0x0800;

/// IEEE 802 local experimental EtherTypes; the kernel never handles these itself.
const ETHERTYPE_TEST: u16 = 0x88b5;
const ETHERTYPE_TEST2: u16 = 0x88b6;

const TEST_SRC_MAC: MacAddr = MacAddr([0x02, 0x00, 0x00, 0x00, 0x00, 0x01]);
const BROADCAST_MAC: MacAddr = MacAddr([0xff; 6]);

/// How long to wait before deciding a frame is not coming.
const TIMEOUT: Duration = Duration::from_millis(300);

const PAYLOAD: &[u8] = b"octopos packet test";

fn loopback_id() -> InterfaceId {
    loopback().expect("loopback interface").unwrap().id
}

fn open_packet(
    interface: Option<InterfaceId>,
    ether_type: Option<u16>,
) -> Result<Socket, SysError> {
    let socket = Socket::new(SocketType::Packet, SockAddr::link(interface, ether_type))?;
    set_receive_timeout(&socket, 3 * TIMEOUT);
    Ok(socket)
}

fn set_receive_timeout(socket: &Socket, timeout: Duration) {
    socket
        .set_recv_timeout(Some(timeout))
        .expect("set receive timeout");
}

/// Writes an Ethernet frame into `buf` and returns its length.
fn frame(buf: &mut [u8], src: MacAddr, ether_type: u16, payload: &[u8]) -> usize {
    let len = ETH_HEADER_SIZE + payload.len();

    buf[0..6].copy_from_slice(&BROADCAST_MAC.0);
    buf[6..12].copy_from_slice(&src.0);
    buf[12..14].copy_from_slice(&ether_type.to_be_bytes());
    buf[ETH_HEADER_SIZE..len].copy_from_slice(payload);

    len
}

/// Asserts that no frame arrives on `socket` within `TIMEOUT`.
fn assert_nothing_received(socket: &Socket, msg: &str) {
    set_receive_timeout(socket, TIMEOUT);
    let mut buf = [0u8; 64];
    assert_eq!(
        socket.receive(&mut buf).map(|r| r.len()),
        Err(SysError::TimedOut),
        "{msg}"
    );
}

/// Opening and closing works, and the same filter can be opened again.
fn test_open_close() {
    let lo = loopback_id();

    let socket = open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket open");
    drop(socket);

    open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket reopen after close");
}

/// A frame sent on lo comes back unchanged, with the link-layer source filled in.
fn test_round_trip() {
    let lo = loopback_id();
    let socket = open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket open");

    let mut out = [0u8; 64];
    let len = frame(&mut out, TEST_SRC_MAC, ETHERTYPE_TEST, PAYLOAD);

    // interface None falls back to the bound interface
    let n = socket
        .send(&out[..len], SockAddr::any_link())
        .expect("send");
    assert_eq!(n, len, "send must return frame length");

    let mut buf = [0u8; 64];
    let reply = socket.receive(&mut buf).expect("receive");

    assert_eq!(
        reply.data,
        &out[..len],
        "received frame must equal sent frame"
    );
    assert_eq!(
        reply.src,
        SockAddr::Link {
            interface: Some(lo),
            ether_type: Some(ETHERTYPE_TEST),
            mac: TEST_SRC_MAC,
        },
        "source must carry the receiving interface, EtherType and source MAC"
    );
}

/// Sockets only receive frames of the EtherType they are bound to.
fn test_ethertype_filter() {
    let lo = loopback_id();
    let socket_test = open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket open");
    let socket_test2 = open_packet(Some(lo), Some(ETHERTYPE_TEST2)).expect("socket open");

    let mut out = [0u8; 64];
    let len = frame(&mut out, TEST_SRC_MAC, ETHERTYPE_TEST2, PAYLOAD);
    socket_test2
        .send(&out[..len], SockAddr::any_link())
        .expect("send");

    let mut buf = [0u8; 64];
    let reply = socket_test2
        .receive(&mut buf)
        .expect("matching socket must receive");
    assert_eq!(reply.data, &out[..len], "frame mismatch");

    assert_nothing_received(
        &socket_test,
        "socket bound to another EtherType must not receive",
    );
}

/// Every matching socket gets its own copy: two on the same filter, plus one on all EtherTypes.
fn test_fan_out_to_packet_sockets() {
    let lo = loopback_id();
    let socket1 = open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket open");
    let socket2 = open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket open");
    let socket_all = open_packet(Some(lo), None).expect("socket open");

    let mut out = [0u8; 64];
    let len = frame(&mut out, TEST_SRC_MAC, ETHERTYPE_TEST, PAYLOAD);
    socket1
        .send(&out[..len], SockAddr::any_link())
        .expect("send");

    for socket in [&socket1, &socket2, &socket_all] {
        let mut buf = [0u8; 64];
        let reply = socket
            .receive(&mut buf)
            .expect("every matching socket must receive");
        assert_eq!(reply.data, &out[..len], "frame mismatch");
        assert_eq!(
            reply.src,
            SockAddr::Link {
                interface: Some(lo),
                ether_type: Some(ETHERTYPE_TEST),
                mac: TEST_SRC_MAC,
            },
            "an all-EtherType socket must report the frame's real EtherType"
        );
    }
}

/// A packet socket sees IPv4 traffic without taking it away from the kernel's UDP socket.
fn test_fan_out_with_kernel() {
    const IPV4_HEADER_SIZE: usize = 20;
    const UDP_HEADER_SIZE: usize = 8;

    let lo = loopback_id();
    let socket_packet = open_packet(Some(lo), Some(ETHERTYPE_IPV4)).expect("packet socket open");
    let socket_udp = Socket::new(SocketType::Udp, SockAddr::any_inet()).expect("udp socket open");
    let port = ioctl(socket_udp.as_fd(), Ioctl::SOCKET_GET_PORT, 0).expect("ioctl get port") as u16;

    socket_udp
        .send(PAYLOAD, SockAddr::inet(Ipv4Addr::LOOPBACK, port))
        .expect("udp send");

    let mut buf = [0u8; 128];
    let reply = socket_udp
        .receive(&mut buf)
        .expect("udp socket must still receive");
    assert_eq!(reply.data, PAYLOAD, "udp payload mismatch");

    let reply = socket_packet
        .receive(&mut buf)
        .expect("packet socket must receive a copy");
    let frame = reply.data;
    assert_eq!(
        reply.src,
        SockAddr::Link {
            interface: Some(lo),
            ether_type: Some(ETHERTYPE_IPV4),
            mac: MacAddr(frame[6..12].try_into().unwrap()),
        },
        "source mismatch"
    );
    assert_eq!(
        u16::from_be_bytes([frame[12], frame[13]]),
        ETHERTYPE_IPV4,
        "frame must keep its Ethernet header"
    );
    assert_eq!(
        frame[ETH_HEADER_SIZE], 0x45,
        "expected IPv4 without options"
    );

    let start = ETH_HEADER_SIZE + IPV4_HEADER_SIZE + UDP_HEADER_SIZE;
    assert!(reply.len() >= start + PAYLOAD.len(), "frame too short");
    assert_eq!(
        &buf[start..start + PAYLOAD.len()],
        PAYLOAD,
        "frame must carry the UDP payload"
    );
}

/// A socket bound to any interface needs one at send time, and reports where frames arrived.
fn test_unbound_interface() {
    let lo = loopback_id();
    let socket = open_packet(None, Some(ETHERTYPE_TEST)).expect("socket open");

    let mut out = [0u8; 64];
    let len = frame(&mut out, TEST_SRC_MAC, ETHERTYPE_TEST, PAYLOAD);

    assert_eq!(
        socket.send(&out[..len], SockAddr::any_link()),
        Err(SysError::InvalidArgument),
        "send with no interface anywhere must fail"
    );

    socket
        .send(&out[..len], SockAddr::link(Some(lo), None))
        .expect("send on explicit interface");

    let mut buf = [0u8; 64];
    let reply = socket.receive(&mut buf).expect("receive");
    assert_eq!(reply.data, &out[..len], "frame mismatch");
    assert_eq!(
        reply.src,
        SockAddr::Link {
            interface: Some(lo),
            ether_type: Some(ETHERTYPE_TEST),
            mac: TEST_SRC_MAC,
        },
        "an any-interface socket must report the receiving interface"
    );
}

/// Bad bind addresses and bad send destinations are rejected.
fn test_reject_invalid_addresses() {
    assert_eq!(
        open_packet(Some(InterfaceId(0xfffe)), None).err(),
        Some(SysError::NoDevice),
        "bind to a missing interface must fail"
    );
    assert_eq!(
        Socket::new(SocketType::Packet, SockAddr::any_inet()).err(),
        Some(SysError::InvalidArgument),
        "packet socket must reject an inet bind address"
    );
    assert_eq!(
        Socket::new(SocketType::Udp, SockAddr::any_link()).err(),
        Some(SysError::InvalidArgument),
        "udp socket must reject a link bind address"
    );

    let lo = loopback_id();
    let socket = open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket open");

    let mut out = [0u8; 64];
    let len = frame(&mut out, TEST_SRC_MAC, ETHERTYPE_TEST, PAYLOAD);
    assert_eq!(
        socket.send(&out[..len], SockAddr::inet(Ipv4Addr::LOOPBACK, 0)),
        Err(SysError::InvalidArgument),
        "send with an inet destination must fail"
    );
    assert_eq!(
        socket.send(&out[..len], SockAddr::link(Some(InterfaceId(0xfffe)), None)),
        Err(SysError::NoDevice),
        "send on a missing interface must fail"
    );

    assert_eq!(
        ioctl(socket.as_fd(), Ioctl::SOCKET_GET_PORT, 0),
        Err(SysError::InvalidArgument),
        "packet sockets have no port"
    );
}

/// Frames must hold an Ethernet header and fit in a standard frame; both bounds are inclusive.
fn test_frame_size_limits() {
    let lo = loopback_id();
    let socket = open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket open");
    let dest = SockAddr::link(None, None);

    let mut out = [0u8; ETH_MAX_FRAME + 1];
    frame(&mut out, TEST_SRC_MAC, ETHERTYPE_TEST, &[]);

    assert_eq!(
        socket.send(&out[..ETH_HEADER_SIZE - 1], dest),
        Err(SysError::InvalidArgument),
        "frame shorter than the Ethernet header must be rejected"
    );
    assert_eq!(
        socket.send(&out[..ETH_MAX_FRAME + 1], dest),
        Err(SysError::MessageTooLarge),
        "frame longer than 1514 bytes must be rejected"
    );

    let mut buf = [0u8; ETH_MAX_FRAME + 1];

    socket
        .send(&out[..ETH_HEADER_SIZE], dest)
        .expect("header-only frame must be accepted");
    let reply = socket.receive(&mut buf).expect("receive header-only frame");
    assert_eq!(
        reply.len(),
        ETH_HEADER_SIZE,
        "header-only frame length mismatch"
    );

    socket
        .send(&out[..ETH_MAX_FRAME], dest)
        .expect("1514-byte frame must be accepted");
    let reply = socket.receive(&mut buf).expect("receive full-size frame");
    assert_eq!(
        reply.len(),
        ETH_MAX_FRAME,
        "full-size frame length mismatch"
    );
}

/// The receive timeout applies to packet sockets.
fn test_receive_timeout() {
    let lo = loopback_id();
    let socket = open_packet(Some(lo), Some(ETHERTYPE_TEST)).expect("socket open");

    let start = uptime();
    assert_nothing_received(&socket, "receive with nothing sent must time out");
    assert!(
        uptime() - start >= TIMEOUT,
        "receive must not time out before the deadline"
    );
}

fn main(_args: Args) {
    test_open_close();
    test_round_trip();
    test_ethertype_filter();
    test_fan_out_to_packet_sockets();
    test_fan_out_with_kernel();
    test_unbound_interface();
    test_reject_invalid_addresses();
    test_frame_size_limits();
    test_receive_timeout();
}

user::entry!(main);
