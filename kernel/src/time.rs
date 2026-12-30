use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;

use crate::param::TIMEBASE_HZ;
use crate::riscv::registers::time;
use crate::rtc;
use crate::syscall::{Result, SysError};

const NS_PER_COUNT: usize = 1_000_000_000 / TIMEBASE_HZ;
const _: () = assert!(1_000_000_000 % TIMEBASE_HZ == 0);

/// Returns the elapsed time since boot.
///
/// Unlike `TICKS`, this advances between timer interrupts.
/// Use this to measure elapsed time, and `TICKS` for deadlines.
pub fn uptime() -> Duration {
    // SAFETY: timer_init enables supervisor access through `mcounteren` on every hart.
    Duration::from_nanos((unsafe { time::read() } * NS_PER_COUNT) as u64)
}

/// Latest time the clock can be set to.
/// 30 years before it does not fit into the return value of a syscall.
const MAX_REALTIME: Duration =
    Duration::from_secs(i64::MAX as u64 / 1_000_000_000 - 30 * 365 * 24 * 60 * 60);

/// Wall time at boot in nanoseconds since 1970 (UTC).
static REALTIME_OFFSET: AtomicU64 = AtomicU64::new(0);

/// Returns the wall time, since 1970 (UTC).
///
/// Can jump in either direction when the clock is set.
/// Use [`uptime`] to measure elapsed time.
pub fn realtime() -> Duration {
    uptime() + Duration::from_nanos(REALTIME_OFFSET.load(Ordering::Relaxed))
}

/// Sets the wall time, since 1970 (UTC).
///
/// Fails with `InvalidArgument` if it is before the current uptime or after `MAX_REALTIME`.
pub fn set_realtime(time: Duration) -> Result<()> {
    ensure!(time <= MAX_REALTIME, SysError::InvalidArgument);
    let offset = time
        .checked_sub(uptime())
        .ok_or(SysError::InvalidArgument)?;
    REALTIME_OFFSET.store(offset.as_nanos() as u64, Ordering::Relaxed);
    Ok(())
}

/// Starts the wall clock from the RTC.
///
/// # Safety
/// Must be called once, by a single hart, with the RTC mapped.
pub unsafe fn init() {
    // SAFETY: rtc is mapped and called by a single hart.
    if set_realtime(unsafe { rtc::read() }).is_ok() {
        println!("time init - rtc ok");
    } else {
        println!("time init - rtc failed");
    }
}
