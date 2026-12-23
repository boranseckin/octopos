#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::process::sleep;

const USAGE: &str = "usage: sleep <seconds>";

fn main(args: Args) {
    if args.len() != 1 {
        exit_with_msg(USAGE);
    }

    let secs = args.get(0).expect("one argument");
    let secs = secs
        .parse()
        .ok()
        .or_exit(format_args!("sleep: invalid duration {secs}"));

    sleep(Duration::from_secs(secs)).or_exit("sleep: cannot sleep");
}

user::entry!(main);
