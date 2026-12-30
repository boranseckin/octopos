//! Goldfish RTC, the real-time clock of QEMU

use core::ptr;
use core::time::Duration;

use crate::memlayout::RTC;

/// Low 32 bits of the time. Reading this latches the high bits into `TIME_HIGH`.
const TIME_LOW: usize = 0x0;
/// High 32 bits of the time, captured when `TIME_LOW` was read last.
const TIME_HIGH: usize = 0x4;

fn read_reg(offset: usize) -> u32 {
    // SAFETY: RTC is mapped and offset is one of the register constants.
    unsafe { ptr::read_volatile((RTC + offset) as *const u32) }
}

/// Returns the time since 1970 (UTC).
///
/// # Safety
/// RTC must be mapped, and calls must not overlap, since they can share the latch for high bits.
pub unsafe fn read() -> Duration {
    let low = read_reg(TIME_LOW) as u64;
    let high = read_reg(TIME_HIGH) as u64;
    Duration::from_nanos((high << 32) | low)
}
