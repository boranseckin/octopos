#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::mkdir;

const USAGE: &str = "usage: mkdir <directory>...";

fn main(args: Args) {
    if args.is_empty() {
        exit_with_msg(USAGE);
    }

    for dir in args {
        mkdir(dir).or_exit(format_args!("mkdir: failed to create {dir}"));
    }
}

user::entry!(main);
