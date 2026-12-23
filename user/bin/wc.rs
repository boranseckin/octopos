#![no_std]
#![no_main]

use user::prelude::*;

use user::io::Stdin;

fn wc(src: &mut impl Read, name: &str) {
    let mut lines = 0;
    let mut words = 0;
    let mut bytes = 0;
    let mut in_word = false;

    let mut buf = [0u8; 512];

    loop {
        let n = src.read(&mut buf).or_exit("wc: read error");
        if n == 0 {
            println!("{lines} {words} {bytes} {name}");
            return;
        }

        bytes += n;
        for &byte in &buf[..n] {
            lines += usize::from(byte == b'\n');
            let space = byte.is_ascii_whitespace();
            words += usize::from(!space && !in_word);
            in_word = !space;
        }
    }
}

fn main(args: Args) {
    if args.is_empty() {
        wc(&mut Stdin, "");
        exit(0);
    }

    for name in args {
        let mut file = File::open(name).or_exit(format_args!("wc: cannot open {name}"));
        wc(&mut file, name);
    }
}

user::entry!(main);
