use core::time::Duration;

use crate::syscall::raw;

/// Returns the elapsed time since boot.
///
/// Corresponds to [`Syscall::Uptime`](kernel::abi::Syscall::Uptime).
pub fn uptime() -> Duration {
    Duration::from_nanos(raw::uptime() as u64)
}
