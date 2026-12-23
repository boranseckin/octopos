#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::unlink;

fn main(args: Args) {
    if args.is_empty() {
        exit_with_msg("usage: rm files...");
    }

    for name in args {
        if let Err(e) = unlink(name) {
            eprintln!("rm: {} ({})", e, name);
            break;
        }
    }
}

user::entry!(main);
