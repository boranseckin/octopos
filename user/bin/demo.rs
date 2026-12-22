#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::io::pipe;
use user::process::{fork, getpid, sleep, uptime, wait};

const SLEEP: Duration = Duration::from_secs(1);

// Must match the -smp value in .cargo/config.toml so we actually saturate all available hardware
// threads.
const NCPU: usize = 4;

fn main(_args: Args) {
    println!("PID: {}  |  Uptime: {} s", getpid(), uptime().as_secs());
    println!();

    demo_process_management();
    demo_pipe_ipc();
    demo_parallel_timing();

    println!("done");
}

user::entry!(main);

// Demonstrates that the kernel manages multiple processes simultaneously.
//
// We fork NCPU children, record the PIDs returned by fork() in the parent, then wait for all of
// them. The children do nothing but exit immediately; the interesting part is that the kernel
// assigns each a distinct PID and schedules them across available CPUs before returning to the
// parent's wait.
fn demo_process_management() {
    println!("[1] Process Management");
    println!("    Forking {} worker processes...", NCPU);

    let mut child_pids = [0; NCPU];
    for slot in child_pids.iter_mut() {
        match fork().unwrap_or_else(|_| exit_with_msg("demo: fork failed")) {
            0 => exit(0),
            pid => *slot = pid,
        }
    }

    for (i, &pid) in child_pids.iter().enumerate() {
        println!("    Worker {}: PID {}", i + 1, pid);
    }

    for _ in 0..NCPU {
        wait().expect("demo: wait failed");
    }
    println!("    All {} workers exited.", NCPU);
    println!();
}

// Demonstrates inter-process communication using a kernel pipe.
//
// A child process writes a message into the write-end of the pipe; the parent blocks on a read from
// the read-end. This round-trip exercises the pipe buffer, the blocking read path, and EOF
// signalling on close.
fn demo_pipe_ipc() {
    println!("[2] Pipe IPC");

    let (mut read_file, mut write_file) =
        pipe().unwrap_or_else(|_| exit_with_msg("demo: pipe failed"));

    match fork().unwrap_or_else(|_| exit_with_msg("demo: fork failed")) {
        0 => {
            read_file.close().expect("demo: close failed");
            write_file
                .write_all(b"Hello from child!")
                .expect("demo: write failed");
            write_file.close().expect("demo: close failed");
            exit(0);
        }
        child_pid => {
            write_file.close().expect("demo: close failed");

            let mut buf = [0u8; 64];
            let n = read_file.read(&mut buf).expect("demo: read failed");
            read_file.close().expect("demo: close failed");

            wait().expect("demo: wait failed");

            let msg = str::from_utf8(&buf[..n]).unwrap_or("(invalid utf-8)");
            println!(
                "    Producer PID {}  ->  {} bytes: \"{}\"",
                child_pid, n, msg
            );
        }
    }
    println!();
}

// Demonstrates true parallelism across multiple CPUs.
//
// NCPU workers each sleep for SLEEP long. If the kernel correctly distributes runnable
// processes across all four CPUs, the total wall-clock time is approximately SLEEP rather
// than NCPU * SLEEP. The measured speedup factor should be close to the number of CPUs.
fn demo_parallel_timing() {
    println!(
        "[3] Parallel Timing ({} CPUs x {} ms)",
        NCPU,
        SLEEP.as_millis()
    );
    let serial = (SLEEP * NCPU as u32).as_millis();
    println!("    Serial estimate:  {} ms", serial);
    println!("    Spawning workers...");

    let start = uptime();

    for _ in 0..NCPU {
        if fork().unwrap_or_else(|_| exit_with_msg("demo: fork failed")) == 0 {
            sleep(SLEEP).expect("demo: sleep failed");
            exit(0);
        }
    }

    for _ in 0..NCPU {
        wait().expect("demo: wait failed");
    }

    let elapsed = uptime().saturating_sub(start).as_millis();
    println!("    Parallel actual:  {} ms", elapsed);
    // Round to the nearest integer: `sleep` waits slightly longer than asked, so rounding down
    // would report less than the real speedup.
    if let Some(speedup) = (serial + elapsed / 2).checked_div(elapsed) {
        println!("    Speedup:          ~{}x  (ideal: {}x)", speedup, NCPU);
    }
    println!();
}
