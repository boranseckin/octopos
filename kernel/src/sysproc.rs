use core::sync::atomic::Ordering;
use core::time::Duration;

use crate::abi::ProcState;
use crate::memlayout::QEMU_POWER;
use crate::param::NPROC;
use crate::proc::{self, Channel, ExitStatus, KillCause, Pid, RawProc};
use crate::rng;
use crate::syscall::{Result, SysError, SyscallArgs};
use crate::time;
use crate::trap::{TICKS, ms_to_ticks};

/// Operations of [`Syscall::Proc`](crate::syscall::Syscall::Proc).
#[repr(usize)]
pub enum ProcOp {
    /// Writes the process table slot at index `a2` into `a1`.
    /// Indices run from 0 to `NoEntry`; an unused slot is written zeroed, with state `Unused`.
    /// The listing could miss a process that started or exited during iteration.
    Get = 1,
}

impl TryFrom<usize> for ProcOp {
    type Error = SysError;

    fn try_from(value: usize) -> core::result::Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Get),
            _ => Err(SysError::InvalidArgument),
        }
    }
}

/// Implements [Syscall::Proc](crate::syscall::Syscall::Proc).
pub fn sys_proc(args: &SyscallArgs) -> Result<usize> {
    let op = ProcOp::try_from(args.get_int(0) as usize)?;
    let raw_proc_va = args.get_addr(1);

    match op {
        ProcOp::Get => {
            let index = args.get_int(2) as usize;

            if index >= NPROC {
                err!(SysError::NoEntry);
            }

            let proc = proc::PROC_TABLE.get(index);
            let mut raw_proc = RawProc::from(proc);

            if raw_proc.state == ProcState::Unused as u8 {
                raw_proc = RawProc::default();
            }

            proc::copy_struct_to_user(&raw_proc, raw_proc_va)?;
        }
    }

    Ok(0)
}

/// Implements [Syscall::Exit](crate::syscall::Syscall::Exit).
pub fn sys_exit(args: &SyscallArgs) -> ! {
    let n = args.get_int(0);
    // use lowest byte for exit status
    proc::exit(ExitStatus::Exited(n as u8));
}

/// Implements [Syscall::Getpid](crate::syscall::Syscall::Getpid).
pub fn sys_getpid(args: &SyscallArgs) -> Result<usize> {
    let pid = args.proc().inner.lock().pid;
    Ok(*pid)
}

/// Implements [Syscall::Fork](crate::syscall::Syscall::Fork).
pub fn sys_fork(_args: &SyscallArgs) -> Result<usize> {
    Ok(*proc::fork()?)
}

/// Implements [Syscall::Wait](crate::syscall::Syscall::Wait).
pub fn sys_wait(args: &SyscallArgs) -> Result<usize> {
    let addr = args.get_addr(0);
    Ok(*proc::wait(addr)?)
}

/// Implements [Syscall::Grow](crate::syscall::Syscall::Grow).
pub fn sys_grow(args: &SyscallArgs) -> Result<usize> {
    let size = args.get_int(0);
    let flags = args.get_raw(1);

    if flags & !1 != 0 {
        err!(SysError::InvalidArgument);
    }

    let addr = args.proc().size.load(Ordering::Relaxed);

    unsafe { proc::grow(size, flags & 1 == 1)? };
    Ok(addr)
}

/// Implements [Syscall::Sleep](crate::syscall::Syscall::Sleep).
pub fn sys_sleep(args: &SyscallArgs) -> Result<usize> {
    let ms = args.get_raw(0);

    // the current tick is already partly over, so wait one extra to sleep for at least `ms`.
    // 0 returns immediately.
    let ticks_to_wait = if ms == 0 { 0 } else { ms_to_ticks(ms) + 1 };

    let mut ticks = TICKS.lock();
    let ticks0 = *ticks;

    while *ticks - ticks0 < ticks_to_wait {
        if proc::current_proc().kill_cause().is_some() {
            err!(SysError::Interrupted);
        }

        ticks = proc::sleep(Channel::Ticks, ticks);
    }

    Ok(0)
}

/// Implements [Syscall::Kill](crate::syscall::Syscall::Kill).
pub fn sys_kill(args: &SyscallArgs) -> Result<usize> {
    // validate cause before pid.
    let cause =
        KillCause::try_from(u8::try_from(args.get_raw(1)).map_err(|_| SysError::InvalidArgument)?)?;
    let pid = Pid::from_raw(args.get_raw(0)).ok_or(SysError::NoProcess)?;

    proc::kill(pid, cause)?;

    Ok(0)
}

/// Implements [Syscall::Uptime](crate::syscall::Syscall::Uptime).
pub fn sys_uptime(_args: &SyscallArgs) -> Result<usize> {
    Ok(time::uptime().as_nanos() as usize)
}

/// Implements [Syscall::Time](crate::syscall::Syscall::Time).
pub fn sys_time(_args: &SyscallArgs) -> Result<usize> {
    Ok(time::realtime().as_nanos() as usize)
}

/// Implements [Syscall::SetTime](crate::syscall::Syscall::SetTime).
pub fn sys_set_time(args: &SyscallArgs) -> Result<usize> {
    let time = args.get_raw(0);
    time::set_realtime(Duration::from_nanos(time as u64))?;
    Ok(0)
}

const RANDOM_CHUNK: usize = 256;

/// Implements [Syscall::Random](crate::syscall::Syscall::Random).
pub fn sys_random(args: &SyscallArgs) -> Result<usize> {
    let dest = args.get_addr(0);
    let len = args.get_int(1) as usize;

    // copy in chunks to avoid allocating memory
    let mut chunk = [0u8; RANDOM_CHUNK];

    for offset in (0..len).step_by(RANDOM_CHUNK) {
        let n = (len - offset).min(RANDOM_CHUNK);
        rng::rand_bytes(&mut chunk[..n]);
        proc::copy_to_user(&chunk[..n], dest + offset)?;
    }

    Ok(0)
}

/// Implements [Syscall::Poweroff](crate::syscall::Syscall::Poweroff).
pub fn sys_poweroff(args: &SyscallArgs) -> ! {
    let code = match args.get_int(0) as u32 {
        0 => 0x5555,
        c => (c << 16) | 0x3333,
    };

    println!("! powering off...");

    unsafe { *(QEMU_POWER as *mut u32) = code };

    unreachable!("poweroff failed");
}

/// Implements [Syscall::Reboot](crate::syscall::Syscall::Reboot).
pub fn sys_reboot(_args: &SyscallArgs) -> ! {
    println!("! rebooting...");

    unsafe { *(QEMU_POWER as *mut u32) = 0x7777 };

    unreachable!("reboot failed");
}
