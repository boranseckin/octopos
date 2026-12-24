#![no_std]
#![no_main]

use core::mem;

use user::prelude::*;

use user::alloc::collections::VecDeque;
use user::io::{Stdin, Stdout};

const USAGE: &str = "usage: tail [-n <count>] [<file>]";

const DEFAULT_COUNT: usize = 5;

/// Prints the last `count` lines of `src`.
fn tail(src: &mut impl Read, count: usize) {
    if count == 0 {
        return;
    }

    let mut lines: VecDeque<Vec<u8>> = VecDeque::new();
    let mut current: Vec<u8> = vec![];

    let mut chunk = [0u8; 512];

    // keeps only the newest `count` lines.
    let mut push = |line: Vec<u8>| {
        if lines.len() == count {
            lines.pop_front();
        }
        lines.push_back(line);
    };

    loop {
        let n = src.read(&mut chunk).or_exit("tail: cannot read");
        if n == 0 {
            if !current.is_empty() {
                push(current)
            }
            break;
        }

        for piece in chunk[..n].split_inclusive(|b| *b == b'\n') {
            current.extend(piece);
            if piece.ends_with(b"\n") {
                push(mem::take(&mut current))
            }
        }
    }

    for line in lines {
        Stdout
            .write_all(&line)
            .or_exit("tail: cannot write to stdout");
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
                .or_exit(format_args!("tail: invalid count {count}"))
        }
        None => DEFAULT_COUNT,
    };

    let path = args.next();
    if args.next().is_some() {
        exit_with_msg(USAGE);
    }

    match path {
        Some(path) => {
            let mut file = File::open(path).or_exit(format_args!("tail: cannot open {path}"));
            tail(&mut file, count);
        }
        None => tail(&mut Stdin, count),
    }
}

user::entry!(main);
