#![no_std]

pub extern crate alloc;

#[macro_use]
pub mod io;
pub mod dns;
pub mod env;
pub mod fs;
pub mod net;
pub mod prelude;
pub mod process;
pub mod random;
pub mod syscall;

mod heap;
mod line;

use crate::env::Args;
use crate::process::exit;

unsafe extern "Rust" {
    /// The main function of a user program.
    /// Linker matches this symbol by name.
    fn main(args: Args);
}

/// The entry point of every user program.
/// `exec` jumps here with `argc` in `a0` and `argv` in `a1` as if called from C.
///
/// Whichever ELF binary is currently loaded in the memory, this function will jump to its `main()`
/// function. Before the jump happens, the command-line arguments are extracted from the stack and
/// passed to `main()`. After `main()` returns, the process exits with a status code of 0.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.entry")]
extern "C" fn _start(argc: usize, argv: *const *const u8) -> ! {
    unsafe {
        let args = Args::new(argc, argv);
        main(args);
        exit(0);
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    eprintln!("! {}", info);
    exit(1)
}
