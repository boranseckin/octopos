//! Goldfish RTC, the real-time clock of QEMU

use core::ptr;

use crate::memlayout::RTC;

/// Low 32 bits of the time. Reading this latches the high bits into `TIME_HIGH`.
const TIME_LOW: usize = 0x0;
/// High 32 bits of the time, captured when `TIME_LOW` was read last.
const TIME_HIGH: usize = 0x4;

fn read_reg(offset: usize) -> u32 {
    // SAFETY: RTC is mapped and offest is one of the register constants.
    unsafe { ptr::read_volatile((RTC + offset) as *const u32) }
}

/// Returns the nanoseconds since 1970 (UTC).
fn read_ns() -> u64 {
    let low = read_reg(TIME_LOW) as u64;
    let high = read_reg(TIME_HIGH) as u64;
    (high << 32) | low
}

/// Reads the clock and prints it.
///
/// # Safety
/// Must be called once, by a single hart, with the RTC mapped.
pub unsafe fn init() {
    println!("rtc  init - {}", read_ns() / 1_000_000_000);
}
