#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::io::{Ioctl, ioctl};
use user::net::{Socket, SocketType};
use user::process::uptime;

const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_HEADER_SIZE: usize = 8;

/// Odd length on purpose, to exercise the trailing-byte path of the checksum.
const PAYLOAD: &[u8] = b"octopos ping test";

/// Writes an Echo Request into `buf` and returns its length.
fn echo_request(buf: &mut [u8], ident: u16, seq: u16, sum: u16, payload: &[u8]) -> usize {
    let len = ICMP_HEADER_SIZE + payload.len();

    buf[0] = ICMP_ECHO_REQUEST;
    buf[1] = 0; // code
    buf[2..4].copy_from_slice(&sum.to_be_bytes());
    buf[4..6].copy_from_slice(&ident.to_be_bytes());
    buf[6..8].copy_from_slice(&seq.to_be_bytes());
    buf[ICMP_HEADER_SIZE..len].copy_from_slice(payload);

    len
}

/// RFC 1071 internet checksum. A message with a valid checksum sums to zero.
fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;

    let (chunks, remainder) = data.as_chunks::<2>();
    for chunk in chunks {
        sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
    }
    if let [byte] = remainder {
        sum += (*byte as u32) << 8;
    }

    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }

    !(sum as u16)
}

/// The ident a ping socket was bound to. Only tests need it, so `Socket` has no method for it.
fn port(socket: &Socket) -> u16 {
    ioctl(socket.as_fd(), Ioctl::SOCKET_GET_PORT, 0).expect("ioctl get ident") as u16
}

fn open_ping(ident: u16) -> Result<(Socket, u16), SysError> {
    let socket = Socket::new(SocketType::Ping, SockAddr::any_inet_with_port(ident))?;
    let ident = port(&socket);
    Ok((socket, ident))
}

/// Sends an Echo Request to loopback and checks every field of the reply.
fn ping_loopback(socket: &Socket, ident: u16, seq: u16, request: &[u8]) {
    let n = socket
        .send(request, SockAddr::inet(Ipv4Addr::LOOPBACK, 0))
        .expect("send");
    assert_eq!(n, request.len(), "send must return message length");

    let mut buf = [0u8; 64];
    let reply = socket.receive(&mut buf).expect("receive");

    assert_eq!(
        reply.src,
        SockAddr::inet(Ipv4Addr::LOOPBACK, ident),
        "reply source must be loopback, with the socket's ident as port"
    );
    assert_eq!(
        reply.len(),
        ICMP_HEADER_SIZE + PAYLOAD.len(),
        "reply must be the full ICMP message"
    );
    assert_eq!(
        reply.data[0], ICMP_ECHO_REPLY,
        "reply type must be Echo Reply"
    );
    assert_eq!(reply.data[1], 0, "reply code must be zero");
    assert_eq!(checksum(reply.data), 0, "reply checksum must be valid");
    assert_eq!(
        u16::from_be_bytes([reply.data[4], reply.data[5]]),
        ident,
        "reply ident must be the socket's ident"
    );
    assert_eq!(
        u16::from_be_bytes([reply.data[6], reply.data[7]]),
        seq,
        "seq mismatch"
    );
    assert_eq!(&reply.data[ICMP_HEADER_SIZE..], PAYLOAD, "payload mismatch");
}

/// A well-formed Echo Request to loopback gets a matching Echo Reply.
fn test_echo_round_trip() {
    let (socket, ident) = open_ping(0).expect("socket open");

    let mut request = [0u8; 64];
    let len = echo_request(&mut request, 0, 7, 0, PAYLOAD);
    ping_loopback(&socket, ident, 7, &request[..len]);
}

/// The kernel must overwrite the user's ident and recompute the checksum, so garbage in both
/// fields still produces a valid reply addressed to this socket.
fn test_ident_and_checksum_overwritten() {
    let (socket, ident) = open_ping(0).expect("socket open");

    let mut request = [0u8; 64];
    let len = echo_request(&mut request, ident ^ 0xbeef, 3, 0xdead, PAYLOAD);
    ping_loopback(&socket, ident, 3, &request[..len]);
}

/// Replies are delivered by ident, so each socket receives only its own.
fn test_demux_by_ident() {
    let (socket1, ident1) = open_ping(0).expect("socket open");
    let (socket2, ident2) = open_ping(0).expect("socket open");
    assert_ne!(ident1, ident2, "ephemeral idents must be unique");

    let mut request = [0u8; 64];
    let len = echo_request(&mut request, 0, 1, 0, PAYLOAD);
    let dest = SockAddr::inet(Ipv4Addr::LOOPBACK, 0);

    // both replies are queued before either socket receives
    socket1.send(&request[..len], dest).expect("send");
    socket2.send(&request[..len], dest).expect("send");

    let mut buf = [0u8; 64];
    let reply1 = socket1.receive(&mut buf).expect("receive");
    assert!(reply1.len() >= ICMP_HEADER_SIZE, "reply too short");
    assert_eq!(
        u16::from_be_bytes([buf[4], buf[5]]),
        ident1,
        "socket1 got another socket's reply"
    );

    let reply2 = socket2.receive(&mut buf).expect("receive");
    assert!(reply2.len() >= ICMP_HEADER_SIZE, "reply too short");
    assert_eq!(
        u16::from_be_bytes([buf[4], buf[5]]),
        ident2,
        "socket2 got another socket's reply"
    );
}

/// Ephemeral idents are never 0, which is reserved for "pick one".
fn test_ephemeral_ident() {
    let (_socket, ident) = open_ping(0).expect("socket open");
    assert_ne!(ident, 0, "ephemeral ident must not be 0");
}

/// Binding an ident that is already in use fails, and it can be reused after closing.
fn test_duplicate_ident() {
    let (socket, ident) = open_ping(4242).expect("socket open");
    assert_eq!(ident, 4242, "explicit ident must be kept");

    assert_eq!(
        open_ping(4242).err(),
        Some(SysError::AddressInUse),
        "duplicate ident must return AddressInUse"
    );

    drop(socket);

    open_ping(4242).expect("socket reopen after close");
}

/// Ping sockets only send Echo Requests, and only full ICMP headers.
fn test_reject_invalid_messages() {
    let (socket, _) = open_ping(0).expect("socket open");
    let dest = SockAddr::inet(Ipv4Addr::LOOPBACK, 0);

    let mut request = [0u8; 64];
    let len = echo_request(&mut request, 0, 0, 0, PAYLOAD);

    request[0] = ICMP_ECHO_REPLY;
    assert_eq!(
        socket.send(&request[..len], dest),
        Err(SysError::InvalidArgument),
        "non Echo Request type must be rejected"
    );

    request[0] = ICMP_ECHO_REQUEST;
    request[1] = 1;
    assert_eq!(
        socket.send(&request[..len], dest),
        Err(SysError::InvalidArgument),
        "non-zero code must be rejected"
    );

    request[1] = 0;
    assert_eq!(
        socket.send(&request[..ICMP_HEADER_SIZE - 1], dest),
        Err(SysError::InvalidArgument),
        "message shorter than the ICMP header must be rejected"
    );
}

/// Ping sockets share the receive queue with UDP, so the timeout applies to them too.
fn test_receive_timeout() {
    const TIMEOUT: Duration = Duration::from_millis(300);

    let (socket, _) = open_ping(0).expect("socket open");
    socket
        .set_recv_timeout(Some(TIMEOUT))
        .expect("set receive timeout");

    let start = uptime();
    let mut buf = [0u8; 64];
    assert_eq!(
        socket.receive(&mut buf).map(|r| r.len()),
        Err(SysError::TimedOut),
        "receive with no request sent must time out"
    );
    assert!(
        uptime() - start >= TIMEOUT,
        "receive must not time out before the deadline"
    );

    // a reply still arrives before the timeout
    let mut request = [0u8; 64];
    let len = echo_request(&mut request, 0, 9, 0, PAYLOAD);
    socket
        .send(&request[..len], SockAddr::inet(Ipv4Addr::LOOPBACK, 0))
        .expect("send");
    socket
        .receive(&mut buf)
        .expect("reply must arrive before the timeout");
}

/// Echo requests are only answered when sent to one of our own addresses.
fn test_no_reply_unless_unicast() {
    const TIMEOUT: Duration = Duration::from_millis(500);

    let cases = [
        ("subnet broadcast", Ipv4Addr([127, 255, 255, 255])),
        ("another host", Ipv4Addr([127, 0, 0, 2])),
    ];

    for (what, dest) in cases {
        let (socket, _) = open_ping(0).expect("socket open");
        socket
            .set_recv_timeout(Some(TIMEOUT))
            .expect("set receive timeout");

        let mut request = [0u8; 64];
        let len = echo_request(&mut request, 0, 1, 0, PAYLOAD);
        socket
            .send(&request[..len], SockAddr::inet(dest, 0))
            .expect("send");

        let mut buf = [0u8; 64];
        assert_eq!(
            socket.receive(&mut buf).map(|r| r.len()),
            Err(SysError::TimedOut),
            "no reply expected for {what}"
        );
    }
}

fn main(_args: Args) {
    test_echo_round_trip();
    test_ident_and_checksum_overwritten();
    test_demux_by_ident();
    test_ephemeral_ident();
    test_duplicate_ident();
    test_reject_invalid_messages();
    test_receive_timeout();
    test_no_reply_unless_unicast();
}

user::entry!(main);
