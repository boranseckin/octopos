#![no_std]

pub extern crate alloc;

use core::fmt::Write;

#[macro_use]
pub mod io;
pub mod dns;
pub mod env;
pub mod fs;
pub mod net;
pub mod ntp;
pub mod prelude;
pub mod process;
pub mod random;
pub mod syscall;
pub mod time;

mod heap;
mod line;

use crate::env::Args;
use crate::io::Stderr;
use crate::process::{KillCause, exit, getpid, kill};

unsafe extern "Rust" {
    /// The main function of a user program.
    /// Linker matches this symbol with symbol entry! creates.
    fn __user_main(args: Args);
}

/// Each binary must invoke it exactly once with its `main`.
/// It checks the signature of given main function and exports it correctly for `_start` to consume.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        fn __user_main(args: $crate::env::Args) {
            // this annotation makes the compiler check that $main has the correct signature
            let main: fn($crate::env::Args) = $main;
            main(args)
        }
    };
}

/// The entry point of every user program.
/// `exec` jumps here with `argc` in `a0` and `argv` in `a1` as if called from C.
///
/// Whichever ELF binary is currently loaded in the memory, this function will jump to its `main()`
/// function. Before the jump happens, the command-line arguments are extracted from the registers
/// and passed to `main()`. After `main()` returns, the process exits with a status code of 0.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
extern "C" fn _start(argc: usize, argv: *const *const u8) -> ! {
    // SAFETY: exec sets up the argc & argv correctly.
    let args = unsafe { Args::new(argc, argv) };

    // SAFETY: entry! defines this symbol with correct signature.
    unsafe { __user_main(args) };

    exit(0);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let _ = writeln!(Stderr, "! {info}");
    let _ = kill(getpid(), KillCause::Abort);

    // unreachable, usertrap exits before kill returns.
    exit(0x7f)
}
