#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::link;

const USAGE: &str = "usage: ln <source> <target>";

fn main(args: Args) {
    if args.len() != 2 {
        exit_with_msg(USAGE);
    }

    let src = args.get(0).expect("args length checked");
    let dst = args.get(1).expect("args length checked");

    link(src, dst).or_exit(format_args!("ln: failed to link {src} to {dst}"))
}

user::entry!(main);
