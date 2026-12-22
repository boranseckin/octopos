#![no_std]
#![no_main]

use user::prelude::*;

use user::io::pipe;
use user::process::{fork, uptime, wait};

// Upper bound for prime counting.
const LIMIT: usize = 30_000_000;

// Must match the -smp value in .cargo/config.toml so we actually saturate all available hardware
// threads.
const NCPU: usize = 4;

// Returns true if `n` is prime via trial division.
//
// We only test odd divisors after eliminating the even case, which halves the number of divisions.
// Checking up to sqrt(n) is sufficient: if n has a factor larger than sqrt(n) it must also have one
// smaller than sqrt(n).
fn is_prime(n: usize) -> bool {
    if n < 2 {
        return false;
    }
    if n == 2 {
        return true;
    }
    if n.is_multiple_of(2) {
        return false;
    }
    let mut d = 3;
    while d * d <= n {
        if n.is_multiple_of(d) {
            return false;
        }
        d += 2;
    }
    true
}

// Count primes in the half-open range [start, end) using plain trial division.
//
// Clamping start to 2 lets the first worker pass its raw start (0 or 1) without special-casing the
// split logic in main.
fn count_primes(start: usize, end: usize) -> usize {
    let mut count = 0;
    let lo = start.max(2);
    for n in lo..end {
        if is_prime(n) {
            count += 1;
        }
    }
    count
}

fn main(_args: Args) {
    println!("Range: [2, {})  |  Workers: {}", LIMIT, NCPU);
    println!();

    // Parallel phase
    let range_size = LIMIT / NCPU;

    // One pipe per worker; index i of both vectors belongs to worker i.
    let (mut readers, writers): (Vec<File>, Vec<File>) = (0..NCPU)
        .map(|_| pipe().unwrap_or_else(|_| exit_with_msg("primes: pipe failed")))
        .unzip();

    println!("[Parallel]");
    let par_start = uptime();

    for i in 0..NCPU {
        // Each worker is responsible for a contiguous slice of the number line.
        let worker_start = i * range_size;
        let worker_end = if i + 1 == NCPU {
            LIMIT
        } else {
            (i + 1) * range_size
        };

        if fork().unwrap_or_else(|_| exit_with_msg("primes: fork failed")) == 0 {
            // Worker: discard every pipe end we don't need, then count and report. `nth` drops the
            // write ends it skips, and the iterator drops the rest.
            drop(readers);
            let mut writer = writers.into_iter().nth(i).expect("one pipe per worker");

            let count = count_primes(worker_start, worker_end) as u64;

            writer
                .write_all(&count.to_le_bytes())
                .expect("primes: write failed");

            exit(0);
        }

        println!("  Worker {}: [{}, {})", i, worker_start.max(2), worker_end);
    }

    drop(writers);

    for _ in 0..NCPU {
        wait().expect("primes: wait failed");
    }

    let par_elapsed = uptime().saturating_sub(par_start);

    // Sum the partial counts from each worker's pipe.
    let par_total: usize = readers
        .iter_mut()
        .map(|reader| {
            let mut buf = [0u8; 8];
            reader.read_exact(&mut buf).expect("primes: read failed");
            u64::from_le_bytes(buf) as usize
        })
        .sum();

    println!(
        "  Found {} primes  |  Time: {} ms",
        par_total,
        par_elapsed.as_millis()
    );
    println!();

    // Serial phase
    println!("[Serial]");
    let ser_start = uptime();
    let ser_total = count_primes(2, LIMIT);
    let ser_elapsed = uptime().saturating_sub(ser_start);

    println!(
        "  Found {} primes  |  Time: {} ms",
        ser_total,
        ser_elapsed.as_millis()
    );
    println!();

    if par_total != ser_total {
        eprintln!(
            "ERROR: parallel ({}) and serial ({}) counts disagree!",
            par_total, ser_total
        );
        exit(1);
    }

    if let Some(speedup) = ser_elapsed.as_millis().checked_div(par_elapsed.as_millis()) {
        println!("Speedup: ~{}x  (ideal: {}x)", speedup, NCPU);
    } else {
        println!("Parallel time < 1 tick — increase LIMIT for a measurable result.");
    }
}

user::entry!(main);
