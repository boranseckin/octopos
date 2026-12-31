#![no_std]
#![no_main]

use user::prelude::*;

use user::time::{self, DateTime};

fn main(_args: Args) {
    println!("{}", DateTime::from(time::now()));
}

user::entry!(main);
