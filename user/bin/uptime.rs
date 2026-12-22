#![no_std]
#![no_main]

use user::prelude::*;

use user::process::uptime;

fn main(_args: Args) {
    println!("{}", uptime().as_secs());
}

user::entry!(main);
