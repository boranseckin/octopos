#![no_std]
#![no_main]

use user::prelude::*;

use user::process::{ExitStatus, exec, fork, poweroff, wait};

const TESTS: &[&str] = &[
    "/_fs",
    "/_pipe",
    "/_proc",
    "/_fd",
    "/_sbrk",
    "/_cow",
    "/_heap",
    "/_tools",
    "/_netconf",
    "/_packet",
    "/_udp",
    "/_ping",
    "/_dns",
];

/// Written by `test.sh`: the names of the tests to run, or nothing to run them all.
const SELECTION_PATH: &str = "/testmode";

/// Returns the tests to run, in the order of `TESTS`. Exits if a selected name is unknown.
fn select_tests() -> Vec<&'static str> {
    let mut file = File::open(SELECTION_PATH).expect("init checked that it exists");
    let mut selection = vec![0u8; file.stat().expect("stat selection").size as usize];
    file.read_exact(&mut selection).expect("read selection");

    let selection = str::from_utf8(&selection).expect("test names are UTF-8");
    let names: Vec<_> = selection.split_whitespace().collect();

    if let Some(unknown) = names
        .iter()
        .find(|name| !TESTS.contains(&format!("/_{name}").as_str()))
    {
        println!("unknown test {unknown}");
        poweroff(1);
    }

    TESTS
        .iter()
        .copied()
        .filter(|test| names.is_empty() || names.contains(&&test[2..]))
        .collect()
}

fn main(_args: Args) {
    let tests = select_tests();
    println!("running {} tests\n", tests.len());

    let mut passed = 0;
    let mut failed = 0;

    for name in tests {
        print!("test {} ... ", &name[2..]);

        if fork().expect("fork") == 0 {
            exec(name, &[&name[2..]]);
            unreachable!("exec failed");
        }

        let (_pid, status) = wait().expect("wait failed");

        if status == ExitStatus::Exited(0) {
            println!("ok");
            passed += 1;
        } else {
            println!("FAILED");
            failed += 1;
        }
    }

    println!(
        "\ntest result: {}. {} passed; {} failed",
        if failed == 0 { "ok" } else { "FAILED" },
        passed,
        failed,
    );

    poweroff(if failed == 0 { 0 } else { 1 });
}

user::entry!(main);
