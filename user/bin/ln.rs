#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::link;

fn main(args: Args) {
    if args.len() != 3 {
        exit_with_msg("usage: ln old new");
    }

    let old = args.get_str(1).expect("old to be str");
    let new = args.get_str(2).expect("new to be str");

    if let Err(e) = link(old, new) {
        eprintln!("ln: {} ({} -> {})", e, old, new);
    }
}

user::entry!(main);
