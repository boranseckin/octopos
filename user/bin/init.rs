#![no_std]
#![no_main]

use user::prelude::*;

use user::dns;
use user::fs::{mkdir, mknod};
use user::io::{CONSOLE, close, dup};
use user::net::interface_iter;
use user::process::{exec, fork, wait};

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
                eprintln!("init: clear resolv failed: {e}");
            }
        }
        _ => eprintln!("init: mkdir /etc failed"),
    }

    if !test_mode {
        match mkdir("/log") {
            Ok(_) | Err(SysError::AlreadyExists) => {
                if let Err(e) = init_dhcpc() {
                    eprintln!("init: dhcpc failed: {e}");
                }
            }
            _ => eprintln!("init: mkdir /log failed"),
        }
    }

    loop {
        let Ok(pid) = fork() else {
            exit_with_msg("init: fork failed");
        };

        if pid == 0 {
            if !test_mode {
                exec("/sh", &["sh"]);
                exit_with_msg("init: exec sh failed");
            } else {
                exec("/_testrunner", &["testrunner"]);
                exit_with_msg("init: exec testrunner failed");
            }
        }

        loop {
            // this call to wait() returns if the shell exits, or if a parentless process exits
            let wret = wait();
            if let Ok((wpid, _)) = wret {
                if wpid == pid {
                    // shell exited; restart it
                    break;
                }
            } else {
                exit_with_msg("init: wait error");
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
            close(Fd::STDOUT).unwrap_or_else(|e| exit_with_msg(e));
            // Takes the lowest free fd, which is the stdout just closed.
            File::create(&format!("/log/dhcpc.{}", interface.id))
                .unwrap_or_else(|e| exit_with_msg(e))
                .into_fd();
            exec("/dhcpc", &["dhcpc", interface.name()]);
            exit_with_msg("init: exec dhcpc failed");
        }
    }

    Ok(())
}
