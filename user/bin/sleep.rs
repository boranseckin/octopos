#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::process::sleep;

fn main(args: Args) {
    if args.len() != 2 {
        exit_with_msg("usage: sleep <seconds>");
    }

    let Some(secs) = args.args_as_str().next().and_then(|s| s.parse().ok()) else {
        exit_with_msg("sleep: invalid duration");
    };

    if let Err(e) = sleep(Duration::from_secs(secs)) {
        eprintln!("sleep: {}", e);
        exit(1);
    }
}

user::entry!(main);
