#![no_std]
#![no_main]

use user::prelude::*;

use user::process::{KillCause, kill};

const USAGE: &str = "usage: kill [-cause] pid...";

fn main(args: Args) {
    let mut pids = args.args_as_str().peekable();

    let cause = match pids.next_if(|arg| arg.starts_with('-')) {
        Some(option) => option[1..]
            .parse::<u8>()
            .ok()
            .and_then(|number| KillCause::try_from(number).ok())
            .unwrap_or_else(|| exit_with_msg("kill: invalid cause")),
        None => KillCause::Terminate,
    };

    if pids.peek().is_none() {
        exit_with_msg(USAGE)
    }

    for pid in pids {
        let pid = pid.parse::<usize>().unwrap_or_else(|_| {
            exit_with_msg("kill: invalid pid");
        });

        if kill(pid, cause).is_err() {
            eprintln!("kill: failed to kill {}", pid);
        }
    }
}

user::entry!(main);
