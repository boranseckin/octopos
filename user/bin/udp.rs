#![no_std]
#![no_main]

use user::prelude::*;

use user::io::Stdin;
use user::net::{Socket, SocketType};

const USAGE: &str = "usage: udp listen <port>
       udp send <address> <port> [<message>]";

fn main(args: Args) {
    match args.get(0).or_exit(USAGE) {
        "listen" => {
            let port = args.get(1).or_exit(USAGE);
            let port = port
                .parse::<u16>()
                .ok()
                .or_exit(format_args!("invalid port {port}"));

            let socket = Socket::new(SocketType::Udp, SockAddr::any_inet_with_port(port))
                .or_exit("cannot open socket");

            let mut buf = [0u8; 1024];

            loop {
                let reply = socket
                    .receive(&mut buf)
                    .or_exit("cannot receive from socket");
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
            let dest_ip = args.get(1).or_exit(USAGE);
            let dest_ip = dest_ip
                .parse::<Ipv4Addr>()
                .ok()
                .or_exit(format_args!("invalid address {dest_ip}"));

            let dest_port = args.get(2).or_exit(USAGE);
            let dest_port = dest_port
                .parse::<u16>()
                .ok()
                .or_exit(format_args!("invalid port {dest_port}"));

            let dest = SockAddr::inet(dest_ip, dest_port);

            let socket =
                Socket::new(SocketType::Udp, SockAddr::any_inet()).or_exit("cannot open socket");

            // if message is provided, send it directly
            // otherwise read from stdin and send until EOF
            if let Some(message) = args.get(3) {
                socket
                    .send(message.as_bytes(), dest)
                    .or_exit("cannot send to socket");
            } else {
                let mut buf = [0u8; 1024];
                loop {
                    let len = Stdin.read(&mut buf).or_exit("cannot read from stdin");
                    if len == 0 {
                        break;
                    }
                    socket
                        .send(buf[..len].strip_suffix(b"\n").unwrap_or(&buf[..len]), dest)
                        .or_exit("cannot send to socket");
                }
            };
        }

        _ => exit_with_msg(USAGE),
    }
}

user::entry!(main);
