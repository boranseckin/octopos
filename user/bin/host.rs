#![no_std]
#![no_main]

use user::prelude::*;

use user::dns;

const USAGE: &str = "usage: host <name>";

fn main(args: Args) {
    let name = args.get(0).or_exit(USAGE);

    if name.parse::<Ipv4Addr>().is_ok() {
        exit_with_msg("reverse lookups are not supported")
    }

    let addrs = dns::resolve(name).or_exit(format_args!("cannot resolve {name}"));
    for addr in addrs {
        println!("{name} has address {addr}");
    }
}

user::entry!(main);
