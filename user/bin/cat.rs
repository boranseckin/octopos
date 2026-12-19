#![no_std]
#![no_main]

use user::prelude::*;

use user::io::{Stdin, Stdout};

fn cat(src: &mut impl Read) {
    let mut buf = [0u8; 512];

    loop {
        match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => Stdout.write_all(&buf[..n]).expect("cat: write error"),
            Err(_) => exit_with_msg("cat: read error"),
        }
    }
}

fn main(args: Args) {
    if args.len() <= 1 {
        cat(&mut Stdin);
        return;
    }

    for path in args.args_as_str() {
        let Ok(mut file) = File::open(path) else {
            exit_with_msg("cat: cannot open file");
        };

        cat(&mut file);
    }
}

user::entry!(main);
