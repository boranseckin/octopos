#![no_std]
#![no_main]

use user::prelude::*;

use user::io::Stdin;
use user::net::{Socket, SocketType};

const USAGE: &str = "usage: udp listen <port>
       udp send <address> <port> [message]";

fn main(args: Args) {
    if args.len() < 2 {
        exit_with_msg(USAGE);
    }

    match args.get_str(1).unwrap() {
        "listen" => {
            let Some(port) = args.get_str(2) else {
                exit_with_msg(USAGE);
            };

            let port = port.parse::<u16>().unwrap_or_else(|_| {
                exit_with_msg("invalid port number");
            });

            let socket = Socket::new(SocketType::Udp, SockAddr::any_inet_with_port(port))
                .expect("socket failed");

            let mut buf = [0u8; 1024];

            loop {
                let reply = socket.receive(&mut buf).expect("receive failed");
                let (ip, port) = reply.src.ip_port().expect("inet addr");

                println!(
                    "[{}:{}]: {}",
                    ip,
                    port,
                    str::from_utf8(reply.data).unwrap_or("<invalid utf-8>")
                );
            }
        }

        "send" => {
            let Some(dest_ip) = args.get_str(2) else {
                exit_with_msg(USAGE);
            };

            let dest_ip = dest_ip.parse::<Ipv4Addr>().unwrap_or_else(|_| {
                exit_with_msg("net: invalid IP address");
            });

            let Some(dest_port) = args.get_str(3) else {
                exit_with_msg(USAGE);
            };

            let dest_port = dest_port.parse::<u16>().unwrap_or_else(|_| {
                exit_with_msg("net: invalid port number");
            });

            let dest = SockAddr::inet(dest_ip, dest_port);

            let socket = Socket::new(SocketType::Udp, SockAddr::any_inet()).expect("socket failed");

            // if message is provided, send it directly
            // otherwise read from stdin and send until EOF
            if let Some(message) = args.get_str(4) {
                socket.send(message.as_bytes(), dest).expect("send failed");
            } else {
                let mut buf = [0u8; 1024];
                loop {
                    let len = Stdin.read(&mut buf).expect("read failed");
                    if len == 0 {
                        break;
                    }
                    socket
                        .send(buf[..len].strip_suffix(b"\n").unwrap_or(&buf[..len]), dest)
                        .expect("send failed");
                }
            };
        }

        _ => exit_with_msg(USAGE),
    }
}

user::entry!(main);
