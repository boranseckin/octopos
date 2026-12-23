#![no_std]
#![no_main]

use user::prelude::*;

use user::process::poweroff;

const USAGE: &str = "usage: poweroff [<code>]";

fn main(args: Args) {
    let code = match args.get(0) {
        Some(c) => c.parse().ok().or_exit(USAGE),
        None => 0,
    };

    poweroff(code);
}

user::entry!(main);
