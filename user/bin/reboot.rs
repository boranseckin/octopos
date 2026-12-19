#![no_std]
#![no_main]

use user::prelude::*;

use user::process::reboot;

fn main(_args: Args) {
    reboot();
}

user::entry!(main);
