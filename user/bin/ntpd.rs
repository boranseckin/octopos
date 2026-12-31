#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::dns;
use user::ntp::{self, NtpError, Sample};
use user::process::sleep;
use user::time::{self, DateTime};

const USAGE: &str = "usage: ntpd [-q] [<server>]";
const DEFAULT_SERVER: &str = "pool.ntp.org";
const NTP_PORT: u16 = 123;

const SAMPLES: usize = 4;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(1);
const SYNC_INTERVAL: Duration = Duration::from_secs(1024);
const MIN_RETRY: Duration = Duration::from_secs(4);
const MAX_RETRY: Duration = Duration::from_secs(64);

/// Queries `server` a few times and returns the sample with the shortest delay.
fn best_sample(server: SockAddr) -> Result<Sample, NtpError> {
    let mut best: Option<Sample> = None;

    for attempt in 0..SAMPLES {
        if attempt > 0 {
            sleep(SAMPLE_INTERVAL)?;
        }

        let sample = match ntp::query(server, TIMEOUT) {
            Ok(s) => s,
            Err(NtpError::TimedOut) => continue,
            Err(e) => return Err(e),
        };

        if best.is_none_or(|b| sample.delay < b.delay) {
            best = Some(sample);
        }
    }

    best.ok_or(NtpError::TimedOut)
}

/// Corrects the clock once from `host`, and prints the correction.
fn sync(host: &str) -> Result<(), String> {
    let ipv4 = dns::resolve_host(host).map_err(|e| format!("ntpd: cannot resolve {host} ({e})"))?;
    let server = SockAddr::inet(ipv4, NTP_PORT);

    let sample =
        best_sample(server).map_err(|e| format!("ntpd: cannot get time from {host} ({e})"))?;

    let time = sample.time + (time::uptime() - sample.received_at);
    let before = time::now();

    let diff = time.abs_diff(before);
    if diff <= sample.delay / 2 {
        println!(
            "ntpd: clock is within {diff:.3?} of {ipv4} (delay {:.3?})",
            sample.delay
        );
        return Ok(());
    }

    time::set_now(time).map_err(|e| format!("ntpd: cannot set time ({e})"))?;

    let direction = if before < time { "behind" } else { "ahead of" };

    println!("ntpd: time set to {} UTC", DateTime::from(time));
    println!(
        "ntpd: clock was {diff:.3?} {direction} {ipv4} (delay {:.3?})",
        sample.delay
    );

    Ok(())
}

/// Keeps the clock in sync. Retries failures with an increasing delay.
fn run(host: &str) -> ! {
    let mut retry = MIN_RETRY;
    let mut failing = false;

    loop {
        match sync(host) {
            Ok(()) => {
                retry = MIN_RETRY;
                failing = false;
                sleep(SYNC_INTERVAL).or_exit("ntpd: cannot sleep");
            }

            Err(e) => {
                if !failing {
                    println!("{e}");
                }
                failing = true;
                sleep(retry).or_exit("ntpd: cannot sleep");
                retry = (retry * 2).min(MAX_RETRY);
            }
        }
    }
}

fn main(args: Args) {
    let mut args = args.iter().peekable();

    let once = args.next_if_eq(&"-q").is_some();
    let host = args.next().unwrap_or(DEFAULT_SERVER);

    if host.starts_with('-') || args.next().is_some() {
        exit_with_msg(USAGE);
    }

    if !once {
        run(host);
    }

    if let Err(e) = sync(host) {
        exit_with_msg(e);
    }
}

user::entry!(main);
