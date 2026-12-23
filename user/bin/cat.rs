#![no_std]
#![no_main]

use user::prelude::*;

use user::io::{Stdin, Stdout};

fn cat(src: &mut impl Read) {
    let mut buf = [0u8; 512];

    loop {
        match src.read(&mut buf).or_exit("cat: read error") {
            0 => break,
            n => Stdout.write_all(&buf[..n]).or_exit("cat: write error"),
        }
    }
}

fn main(args: Args) {
    if args.is_empty() {
        cat(&mut Stdin);
        return;
    }

    for path in args {
        let mut file = File::open(path).or_exit(format_args!("cat: cannot open {path}"));
        cat(&mut file);
    }
}

user::entry!(main);
