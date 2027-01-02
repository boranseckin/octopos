#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::dns;
use user::fs::{mkdir, mknod};
use user::io::{CONSOLE, close, dup};
use user::net::interface_iter;
use user::process::{exec, fork, sleep, wait};

/// Starts a program in the background, with its stdout written to `log`.
/// `argv[0]` is the name of the program in `/`.
fn spawn_logged(argv: &[&str], log: &str) -> Result<(), SysError> {
    if fork()? == 0 {
        close(Fd::STDOUT).expect("stdout to be open");

        // Takes the lowest free fd, which is the stdout that was just closed.
        // into_fd() to keep the file open for the program.
        File::create(log)
            .or_exit("init: failed to create log file")
            .into_fd();

        let err = exec(&format!("/{}", argv[0]), argv);
        exit_with_msg(format_args!("init: exec {} failed ({err})", argv[0]));
    }
    Ok(())
}

fn main(_args: Args) {
    // The console must stay open as fd 0 for the life of init and everything it forks, so it is
    // released from `File` ownership instead of being closed on drop.
    if let Ok(console) = File::open_with("console", OpenFlag::READ_WRITE) {
        console.into_fd();
    } else {
        mknod("console", CONSOLE, 0).expect("init: cannot create console");
        File::open_with("console", OpenFlag::READ_WRITE)
            .expect("init: cannot open console")
            .into_fd();
    }

    dup(Fd::STDIN).expect("init: dup stdout");
    dup(Fd::STDIN).expect("init: dup stderr");

    let test_mode = File::open("testmode").is_ok();

    match mkdir("/etc") {
        Ok(_) | Err(SysError::AlreadyExists) => {
            if let Err(e) = dns::set_servers(&[]) {
                eprintln!("init: clear resolv failed ({e})");
            }
        }
        Err(e) => eprintln!("init: mkdir /etc failed ({e})"),
    }

    if !test_mode {
        match mkdir("/log") {
            Ok(_) | Err(SysError::AlreadyExists) => {
                for interface in interface_iter() {
                    let interface = match interface {
                        Ok(i) if i.is_loopback() => continue,
                        Ok(i) => i,
                        Err(e) => {
                            eprintln!("init: cannot list interfaces ({e})");
                            break;
                        }
                    };
                    if let Err(e) = spawn_logged(
                        &["dhcpc", interface.name()],
                        &format!("/log/dhcpc.{}", interface.id),
                    ) {
                        eprintln!("init: cannot start dhcpc ({e})");
                        break;
                    }
                }

                if let Err(e) = spawn_logged(&["ntpd"], "/log/ntpd") {
                    eprintln!("init: cannot start ntpd ({e})");
                }
            }
            Err(e) => eprintln!("init: mkdir /log failed ({e})"),
        }
    }

    loop {
        let pid = match fork() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("init: cannot fork ({e})");
                // wait for a child to exit to free a slot and memory.
                if wait().is_err() {
                    // no children, try again later.
                    let _ = sleep(Duration::from_secs(1));
                }
                continue;
            }
        };

        if pid == 0 {
            if !test_mode {
                let err = exec("/sh", &["sh"]);
                exit_with_msg(format_args!("init: exec sh failed ({err})"));
            } else {
                let err = exec("/_testrunner", &["testrunner"]);
                exit_with_msg(format_args!("init: exec testrunner failed ({err})"));
            }
        }

        loop {
            // this call to wait() returns if the shell exits, or if a parentless process exits
            let (wpid, _) = wait().or_exit("init: wait failed");
            if wpid == pid {
                // shell exited; restart it
                break;
            }
        }
    }
}

user::entry!(main);
