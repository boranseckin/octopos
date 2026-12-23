#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::process::{fork, sleep};

fn main(_args: Args) {
    if fork().or_exit("zombie: cannot fork") > 0 {
        sleep(Duration::from_millis(500)).or_exit("zombie: cannot sleep")
    }
    exit(0);
}

user::entry!(main);
