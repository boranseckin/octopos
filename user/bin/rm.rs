#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::unlink;

const USAGE: &str = "usage: rm <file>...";

fn main(args: Args) {
    if args.is_empty() {
        exit_with_msg(USAGE);
    }

    for name in args {
        unlink(name).or_exit(format_args!("rm: cannot remove {name}"));
    }
}

user::entry!(main);
