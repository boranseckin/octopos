#![no_std]
#![no_main]

use user::prelude::*;

use user::process::{KillCause, kill};

const USAGE: &str = "usage: kill [-<cause>] <pid>...";

fn main(args: Args) {
    let mut pids = args.iter().peekable();

    let cause = match pids.next_if(|arg| arg.starts_with('-')) {
        Some(option) => option[1..]
            .parse::<u8>()
            .ok()
            .and_then(|number| KillCause::try_from(number).ok())
            .or_exit("kill: invalid cause"),
        None => KillCause::Terminate,
    };

    if pids.peek().is_none() {
        exit_with_msg(USAGE)
    }

    let mut failed = false;

    for pid in pids {
        let pid = pid
            .parse::<usize>()
            .or_exit(format_args!("kill: invalid pid {pid}"));

        if let Err(e) = kill(pid, cause) {
            eprintln!("kill: cannot kill {pid} ({e})");
            failed = true;
        }
    }

    if failed {
        exit(1);
    }
}

user::entry!(main);
