#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::dns;
use user::net::{Socket, SocketType};
use user::process::sleep;
use user::time::uptime;

const USAGE: &str = "usage: ping <host> [<count>]";

const DEFAULT_COUNT: u16 = 4;

/// Delay between echo requests.
const INTERVAL: Duration = Duration::from_secs(1);

const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ECHO_REPLY: u8 = 0;

/// ICMP header (type, code, checksum, ident, seq) followed by the send time in nanoseconds.
const ICMP_HEADER_SIZE: usize = 8;
const MSG_SIZE: usize = ICMP_HEADER_SIZE + size_of::<u64>();

/// Builds an Echo Request. Checksum and ident are left zero; the kernel fills them in.
fn echo_request(seq: u16, sent: Duration) -> [u8; MSG_SIZE] {
    let mut msg = [0u8; MSG_SIZE];

    msg[0] = ICMP_ECHO_REQUEST;
    msg[1] = 0; // code
    // msg[2..4]: checksum, msg[4..6]: ident
    msg[6..8].copy_from_slice(&seq.to_be_bytes());
    msg[8..].copy_from_slice(&(sent.as_nanos() as u64).to_be_bytes());

    msg
}

/// Parses an Echo Reply, returning its seq and send time, or `None` if it is not a reply.
fn parse_echo_reply(msg: &[u8]) -> Option<(u16, Duration)> {
    if msg.len() < MSG_SIZE || msg[0] != ICMP_ECHO_REPLY {
        return None;
    }

    let seq = u16::from_be_bytes(msg[6..8].try_into().ok()?);
    let sent = u64::from_be_bytes(msg[8..MSG_SIZE].try_into().ok()?);
    let sent = Duration::from_nanos(sent);

    Some((seq, sent))
}

fn main(args: Args) {
    let host = args.get(0).or_exit(USAGE);

    let dest_ip = dns::resolve_host(host).or_exit(format_args!("cannot resolve {host}"));

    // port is ignored by ping sockets, the kernel uses the socket's ident
    let dest = SockAddr::inet(dest_ip, 0);

    let count = match args.get(1) {
        Some(count) => count
            .parse::<u16>()
            .or_exit(format_args!("invalid count {count}")),
        None => DEFAULT_COUNT,
    };

    println!("pinging {host} ({dest_ip})");

    let socket = Socket::new(SocketType::Ping, SockAddr::any_inet()).or_exit("cannot open socket");
    socket
        .set_recv_timeout(Some(Duration::from_secs(1)))
        .or_exit("cannot set receive timeout");

    for seq in 0..count {
        let msg = echo_request(seq, uptime());
        socket.send(&msg, dest).or_exit("cannot send");

        // skip stale replies to earlier requests until ours arrives
        let mut buf = [0u8; 64];
        loop {
            let reply = match socket.receive(&mut buf) {
                Ok(r) => r,
                Err(SysError::TimedOut) => {
                    println!("request timeout for seq={}", seq);
                    break;
                }
                Err(e) => exit_with_msg(format_args!("cannot receive ({e})")),
            };

            let (ip, _) = reply.src.ip_port().expect("inet socket");

            match parse_echo_reply(reply.data) {
                Some((reply_seq, sent)) if reply_seq == seq => {
                    let rtt = uptime().saturating_sub(sent).as_micros();
                    println!(
                        "{} bytes from {}: seq={} time={}.{:03} ms",
                        reply.len(),
                        ip,
                        seq,
                        rtt / 1000,
                        rtt % 1000,
                    );
                    break;
                }
                _ => continue,
            }
        }

        if seq + 1 < count {
            let _ = sleep(INTERVAL);
        }
    }
}

user::entry!(main);
