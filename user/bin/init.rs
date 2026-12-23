#![no_std]
#![no_main]

use core::time::Duration;

use user::prelude::*;

use user::dns;
use user::fs::{mkdir, mknod};
use user::io::{CONSOLE, close, dup};
use user::net::interface_iter;
use user::process::{exec, fork, sleep, wait};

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
                if let Err(e) = init_dhcpc() {
                    eprintln!("init: dhcpc failed ({e})");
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

fn init_dhcpc() -> Result<(), SysError> {
    for interface in interface_iter() {
        let interface = interface?;
        if interface.is_loopback() {
            continue;
        }

        if fork()? == 0 {
            close(Fd::STDOUT).expect("stdout to be open");
            // Takes the lowest free fd, which is the stdout just closed.
            File::create(&format!("/log/dhcpc.{}", interface.id))
                .or_exit("init: failed to create dhcpc file")
                .into_fd();
            let err = exec("/dhcpc", &["dhcpc", interface.name()]);
            exit_with_msg(format_args!("init: exec dhcpc failed ({err})"));
        }
    }

    Ok(())
}
