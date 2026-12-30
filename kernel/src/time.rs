use crate::param::TIMEBASE_HZ;
use crate::riscv::registers::time;

const NS_PER_COUNT: usize = 1_000_000_000 / TIMEBASE_HZ;
const _: () = assert!(1_000_000_000 % TIMEBASE_HZ == 0);

/// Returns the nanoseconds since boot, read from the `time` CSR.
///
/// Unlike `TICKS`, this advances between timer interrupts.
/// Use this to measure elapsed time, and `TICKS` for deadlines.
pub fn uptime_ns() -> usize {
    // SAFETY: timer_init enables supervisor access through `mcounteren` on every hart.
    unsafe { time::read() * NS_PER_COUNT }
}
