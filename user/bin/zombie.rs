#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::process::{fork, sleep};

fn main(_args: Args) {
    if fork().unwrap() > 0 {
        let _ = sleep(Duration::from_millis(500));
    }
    exit(0);
}

user::entry!(main);
