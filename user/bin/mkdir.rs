#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::mkdir;

fn main(args: Args) {
    if args.is_empty() {
        exit_with_msg("usage: mkdir directory...");
    }

    for dir in args {
        if let Err(e) = mkdir(dir) {
            eprintln!("mkdir: {} ({})", e, dir);
            break;
        }
    }
}

user::entry!(main);
