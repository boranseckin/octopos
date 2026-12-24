//! Simple grep implementation.
//! Based on Rob Pike's implementation in The Practice of Programming.

#![no_std]
#![no_main]

use user::prelude::*;

use user::io::{BufReader, Stdin, Stdout};

const USAGE: &str = "usage: grep <pattern> [<file>...]";

/// Exit code for when something matched.
const MATCH_CODE: u8 = 0;
/// Exit code for when nothing matched.
const NO_MATCH_CODE: u8 = 1;
/// Exit code for a failure.
const FAIL_CODE: u8 = 2;

/// Returns whether `pattern` matches anywhere in `text`.
///
/// `^` and `$` anchor to the start and end, `.` matches any byte, and `c*` matches zero or more of
/// `c`.
fn is_match(pattern: &[u8], text: &[u8]) -> bool {
    if pattern.starts_with(b"^") {
        return match_here(&pattern[1..], text);
    }

    (0..=text.len()).any(|start| match_here(pattern, &text[start..]))
}

/// Returns whether `pattern` matches at the start of `text`.
fn match_here(pattern: &[u8], text: &[u8]) -> bool {
    match (pattern, text) {
        ([], _) => true,
        ([c, b'*', rest @ ..], _) => match_star(rest, text, *c),
        ([b'$'], _) => text.is_empty(),
        ([c, rest @ ..], [first, text @ ..]) if *c == b'.' || c == first => match_here(rest, text),
        _ => false,
    }
}

/// Returns whether zero or more of `repeated`, followed by `pattern`, match at the start of `text`.
fn match_star(pattern: &[u8], mut text: &[u8], repeated: u8) -> bool {
    loop {
        if match_here(pattern, text) {
            return true;
        }

        if text.is_empty() || (repeated != b'.' && text[0] != repeated) {
            return false;
        }

        text = &text[1..];
    }
}

/// Prints the lines of `src` that match `pattern`, under its `name` if there is one.
/// Returns whether any line matched.
fn grep(src: impl Read, pattern: &[u8], name: Option<&str>) -> bool {
    let mut matched = false;
    let mut buf = vec![];

    let mut reader = BufReader::new(src);
    while reader
        .read_until(b'\n', &mut buf)
        .or_exit_with_code("grep: cannot read", FAIL_CODE)
        > 0
    {
        if !buf.ends_with(b"\n") {
            buf.push(b'\n');
        }

        if is_match(pattern, &buf[..buf.len() - 1]) {
            if !matched && let Some(name) = name {
                println!("{name}:");
            }

            matched = true;

            Stdout
                .write_all(&buf)
                .or_exit_with_code("grep: cannot write to stdout", FAIL_CODE);
        }

        buf.clear();
    }

    matched
}

fn main(args: Args) {
    let pattern = args.get(0).or_exit_with_code(USAGE, FAIL_CODE).as_bytes();
    let file_count = args.len() - 1;

    if file_count == 0 {
        let matched = grep(Stdin, pattern, None);
        exit(if matched { MATCH_CODE } else { NO_MATCH_CODE });
    }

    let search = |path| {
        File::open(path)
            .inspect_err(|e| eprintln!("grep: cannot open {path} ({e})"))
            .map(|file| grep(file, pattern, (file_count > 1).then_some(path)))
    };

    let results: Vec<_> = args.iter().skip(1).map(search).collect();

    // error wins over a match
    let code = if results.iter().any(Result::is_err) {
        FAIL_CODE
    } else if results.contains(&Ok(true)) {
        MATCH_CODE
    } else {
        NO_MATCH_CODE
    };

    exit(code);
}

user::entry!(main);
