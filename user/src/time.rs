use core::time::Duration;

use kernel::abi::SysError;

use crate::syscall::raw::{self, check_unit};

/// Returns the elapsed time since boot.
///
/// Corresponds to [`Syscall::Uptime`](kernel::abi::Syscall::Uptime).
pub fn uptime() -> Duration {
    Duration::from_nanos(raw::uptime() as u64)
}

/// Returns the wall time since 1970 (UTC).
/// It can jump to the past or the future when time is set using [`set_now`].
/// Use [`uptime`] for measuring elapsed time.
///
/// Corresponds to [`Syscall::Time`](kernel::abi::Syscall::Time).
pub fn now() -> Duration {
    Duration::from_nanos(raw::time() as u64)
}

/// Sets the wall time since 1970 (UTC).
///
/// Corresponds to [`Syscall::SetTime`](kernel::abi::Syscall::SetTime).
pub fn set_now(time: Duration) -> Result<(), SysError> {
    check_unit(raw::set_time(
        usize::try_from(time.as_nanos()).map_err(|_| SysError::InvalidArgument)?,
    ))
}
