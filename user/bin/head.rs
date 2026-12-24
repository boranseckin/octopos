#![no_std]
#![no_main]

use user::prelude::*;

use user::io::{Stdin, Stdout};

const USAGE: &str = "usage: head [-n <count>] [<file>]";

const DEFAULT_COUNT: usize = 5;

/// Prints the first `count` lines of `src`.
fn head(src: &mut impl Read, count: usize) {
    if count == 0 {
        return;
    }

    let mut remaining = count;
    let mut chunk = [0u8; 512];

    while remaining > 0 {
        let n = src.read(&mut chunk).or_exit("head: cannot read");
        if n == 0 {
            break;
        }

        for piece in chunk[..n].split_inclusive(|b| *b == b'\n').take(remaining) {
            Stdout
                .write_all(piece)
                .or_exit("head: cannot write to stdout");

            if piece.ends_with(b"\n") {
                remaining -= 1;
            }
        }
    }
}

fn main(args: Args) {
    let mut args = args.iter().peekable();

    let count = match args.next_if_eq(&"-n") {
        Some(_) => {
            let count = args.next().or_exit(USAGE);
            count
                .parse()
                .ok()
                .or_exit(format_args!("head: invalid count {count}"))
        }
        None => DEFAULT_COUNT,
    };

    let path = args.next();
    if args.next().is_some() {
        exit_with_msg(USAGE);
    }

    match path {
        Some(path) => {
            let mut file = File::open(path).or_exit(format_args!("head: cannot open {path}"));
            head(&mut file, count);
        }
        None => head(&mut Stdin, count),
    }
}

user::entry!(main);
