#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::{rename, resolve_target};

const USAGE: &str = "usage: mv <source> <target>";

fn main(args: Args) {
    if args.len() != 2 {
        exit_with_msg(USAGE);
    }

    let source = args.get(0).expect("checked args len");
    let target = args.get(1).expect("checked args len");

    let target_path =
        resolve_target(source, target).or_exit(format_args!("mv: cannot stat {target}"));

    rename(source, &target_path).or_exit(format_args!("mv: cannot move {source} to {target_path}"));
}

user::entry!(main);
