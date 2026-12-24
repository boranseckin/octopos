#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::rename;

const USAGE: &str = "usage: mv <old> <new>";

fn main(args: Args) {
    if args.len() != 2 {
        exit_with_msg(USAGE);
    }

    let old = args.get(0).expect("checked args len");
    let new = args.get(1).expect("checked args len");

    rename(old, new).or_exit(format_args!("mv: cannot move {old} to {new}"));
}

user::entry!(main);
