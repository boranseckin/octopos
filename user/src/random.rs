use kernel::abi::SysError;

use crate::syscall::raw::{self, check_unit};

/// Fills `buf` with random bytes. The generator is not cryptographically secure.
///
/// Corresponds to [`Syscall::Random`](kernel::abi::Syscall::Random).
pub fn random(buf: &mut [u8]) -> Result<(), SysError> {
    check_unit(raw::random(buf.as_mut_ptr(), buf.len()))
}
