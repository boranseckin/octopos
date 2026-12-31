#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::time::{self, DateTime};

const USAGE: &str = "usage: date [-s <date> <time>]";

fn parse(date: &str, time: &str) -> Option<DateTime> {
    let mut date = date.split("-");
    let year = date.next()?.parse().ok()?;
    let month = date.next()?.parse().ok()?;
    let day = date.next()?.parse().ok()?;
    if date.next().is_some() {
        return None;
    }

    let mut time = time.split(":");
    let hour = time.next()?.parse().ok()?;
    let minute = time.next()?.parse().ok()?;
    let second = time.next()?.parse().ok()?;
    if time.next().is_some() {
        return None;
    }

    DateTime::new(year, month, day, hour, minute, second)
}

fn main(args: Args) {
    if args.len() == 3 && args.get(0) == Some("-s") {
        let date = args.get(1).or_exit(USAGE);
        let time = args.get(2).or_exit(USAGE);
        let datetime =
            parse(date, time).or_exit(format_args!("date: invalid date time {date} {time}"));
        time::set_now(Duration::from(datetime)).or_exit("date: cannot set now");
    } else if !args.is_empty() {
        exit_with_msg(USAGE);
    }

    println!("{} UTC", DateTime::from(time::now()));
}

user::entry!(main);
