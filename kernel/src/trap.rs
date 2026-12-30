use core::fmt;
use core::mem;

use crate::e1000;
use crate::kernelvec::kernelvec;
use crate::memlayout::{E1000_IRQ, TRAMPOLINE, UART0_IRQ, VIRTIO0_IRQ};
use crate::param::{TICKS_PER_SEC, TIMEBASE_HZ};
use crate::plic;
use crate::proc::{self, ExitStatus, KillCause, Proc};
use crate::riscv::interrupts;
use crate::riscv::registers::{satp, scause, sepc, sstatus, stimecmp, stval, stvec, time, tp};
use crate::spinlock::SpinLock;
use crate::syscall::syscall;
use crate::trampoline::{trampoline, userret, uservec};
use crate::uart;
use crate::virtio_disk;
use crate::vm::VA;

pub static TICKS: SpinLock<usize> = SpinLock::new(0, "time");

const MS_PER_TICK: usize = 1000 / TICKS_PER_SEC;

const NS_PER_COUNT: usize = 1_000_000_000 / TIMEBASE_HZ;
const _: () = assert!(1_000_000_000 % TIMEBASE_HZ == 0);

/// Converts milliseconds to ticks, rounding up.
pub fn ms_to_ticks(ms: usize) -> usize {
    ms.div_ceil(MS_PER_TICK)
}

/// Returns the nanoseconds since boot, read from the `time` CSR.
///
/// Unlike `TICKS`, this advances between timer interrupts.
/// Use this to measure elapsed time, and `TICKS` for deadlines.
pub fn uptime_ns() -> usize {
    // SAFETY: timer_init enables supervisor access through `mcounteren` on every hart.
    unsafe { time::read() * NS_PER_COUNT }
}

/// Marks the current process as killed by a fault, and prints why.
fn kill_for_fault(proc: &Proc, except: scause::Exception, details: Option<&dyn fmt::Display>) {
    let cause = match except {
        scause::Exception::IllegalInstruction => KillCause::IllegalInstruction,
        scause::Exception::Unknown => KillCause::IllegalInstruction,

        scause::Exception::InstructionAddressMisaligned => KillCause::BusError,
        scause::Exception::StoreAddressMisaligned => KillCause::BusError,

        scause::Exception::InstructionAccessFault => KillCause::SegmentationFault,
        scause::Exception::InstructionPageFault => KillCause::SegmentationFault,
        scause::Exception::LoadAccessFault => KillCause::SegmentationFault,
        scause::Exception::LoadPageFault => KillCause::SegmentationFault,
        scause::Exception::StoreAccessFault => KillCause::SegmentationFault,
        scause::Exception::StorePageFault => KillCause::SegmentationFault,

        scause::Exception::Breakpoint => KillCause::Breakpoint,

        scause::Exception::EnvironmentCall => unreachable!(),
    };

    let (pid, name) = {
        let mut inner = proc.inner.lock();
        inner.mark_killed(cause);
        (inner.pid, inner.name)
    };

    // only print from kernel in debug.
    // in release, user space learns the cause from wait.
    if cfg!(debug_assertions) {
        let reason = fmt::from_fn(|f| match details {
            Some(d) => write!(f, "{except} ({d})"),
            None => write!(f, "{except}"),
        });

        let _lock = proc::lock_current_cpu();
        let cpu_id = unsafe { proc::current_id() };

        println!(
            "! hart {} trap from proc {} ({}): killed due to {} sepc=0x{:x} stval=0x{:x}",
            cpu_id,
            pid,
            name,
            reason,
            unsafe { sepc::read() },
            unsafe { stval::read() },
        );
    }
}

/// Handles an interrupt, exception, or system call from user space.
///
/// # Safety
/// Called from `trampoline.rs`
#[unsafe(no_mangle)]
pub unsafe fn usertrap() {
    unsafe {
        // make sure interrupt came from user space
        assert!(
            (sstatus::read() & sstatus::SPP) == 0,
            "usertrap: not from user mode"
        );

        // send subsequent interrupts and exceptions to kerneltrap, since we are in kernel mode now
        stvec::write(kernelvec as *const () as usize);

        let (proc, data) = proc::current_proc_and_data_mut();
        let (pagetable, trapframe) = data.pagetable_and_trapframe_mut();

        // save user program counter in case, this handler yields to another core, and the new core
        // switches to user space, overwriting sepc.
        trapframe.epc = sepc::read();

        let scause = scause::Scause::from(scause::read());
        let mut which_dev = None;

        match scause.cause() {
            // System call
            scause::Trap::Exception(scause::Exception::EnvironmentCall) => {
                if let Some(cause) = proc.kill_cause() {
                    proc::exit(ExitStatus::Killed(cause));
                }

                // sepc points to the ecall instruction, but we want to return to the next instruction.
                trapframe.epc += 4;

                // an interrupt will change sepc, scause, and sstatus, so enable only now that we're
                // done with those registers.
                interrupts::enable();

                syscall(trapframe);
            }

            // page fault on lazily-allocated page
            scause::Trap::Exception(except)
                if except == scause::Exception::StorePageFault
                    || except == scause::Exception::LoadPageFault =>
            {
                // vmfault handles the page fault
                // if err, either out-of-memory or out-of-bound, kill the process
                if let Err(e) = pagetable.vmfault(VA::from(stval::read())) {
                    kill_for_fault(proc, except, Some(&e));
                }
            }

            // device interrupt
            scause::Trap::Interrupt(intr)
                if {
                    which_dev = device_interrupt(intr);
                    which_dev.is_some()
                } =>
            {
                // dev_intr handles the interrupt if it is a device interrupt
                // nothing to do
            }

            // any other interrupt that device_interrupt did not handle should not be enabled
            // this is a kernel bug, panic
            scause::Trap::Interrupt(_) => {
                let (pid, name) = {
                    let inner = proc.inner.lock();
                    (inner.pid, inner.name)
                };

                panic!(
                    "! pid {} ({}): unexpected interrupt scause=0x{:x} sepc=0x{:x} stval=0x{:x}",
                    pid,
                    name,
                    scause.bits(),
                    sepc::read(),
                    stval::read(),
                );
            }

            // any other exception must be caused by the instruction the user process ran
            // this is a user bug, kill process
            scause::Trap::Exception(except) => {
                kill_for_fault(proc, except, None);
            }
        }

        if let Some(cause) = proc.kill_cause() {
            proc::exit(ExitStatus::Killed(cause));
        }

        if Some(InterruptType::Timer) == which_dev {
            proc::r#yield();
        }

        usertrapret();
    }
}

/// Returns to user space.
///
/// # Safety
/// Called from `usertrap()`
#[unsafe(no_mangle)]
pub unsafe fn usertrapret() {
    let (proc, data) = proc::current_proc_and_data_mut();

    // we're about to switch the destination of traps from `kerneltrap()` to `usertrap()`, so turn
    // off interrupts until we're back in user space, where `usertrap()` is correct.
    interrupts::disable();

    // send syscalls, interrupts, and exceptions to `uservec` in `trampoline.S`
    let trampoline_uservec =
        TRAMPOLINE + (uservec as *const () as usize - trampoline as *const () as usize);
    unsafe { stvec::write(trampoline_uservec) };

    // set up trapframe values that uservec will need when the process next traps into the kernel.
    let trapframe = data.trapframe_mut();
    trapframe.kernel_satp = unsafe { satp::read() }; // kernel page table
    trapframe.kernel_sp = proc.kstack().top().as_usize(); // process's kernel stack
    trapframe.kernel_trap = usertrap as *const () as usize;
    trapframe.kernel_hartid = unsafe { tp::read() }; // hartid for `current_id()`

    // set up the registers that trampoline.S's sret will use to get to user space.

    // set Supervisor Previous Privilege mode to User.
    let mut x = unsafe { sstatus::read() };
    x &= !sstatus::SPP; // clear SPP to 0 for user mode
    x |= sstatus::SPIE; // enable interrupts in user mode
    unsafe { sstatus::write(x) };

    // set S Exception Program Counter to the saved user pc.
    unsafe { sepc::write(trapframe.epc) };

    // tell trampoline.S the user page table to switch to.
    let user_satp = satp::make(data.pagetable().0.as_pa().as_usize());

    // jump to userret in trampoline.S at the top of memory, which switches to the user page table,
    // restores user registers, and switches to user mode with sret.
    unsafe {
        // calculate the virtual address of userret since we have to use the trampoline base address.
        // directly using `userret` would be an address in the kernel page table.
        let trampoline_userret: usize =
            TRAMPOLINE + (userret as *const () as usize - trampoline as *const () as usize);
        let trampoline_userret: fn(usize) -> ! = mem::transmute(trampoline_userret);
        trampoline_userret(user_satp);
    }
}

/// Interrupts and exceptions from the kernel code go here via `kernelvec`, on whatever the current
/// kernel stack is.
///
/// # Safety
/// Called from `kernelvec.rs`.
#[unsafe(no_mangle)]
pub unsafe fn kerneltrap() {
    unsafe {
        let sepc = sepc::read();
        let sstatus = sstatus::read();
        let scause = scause::Scause::from(scause::read());

        assert!(
            sstatus & sstatus::SPP != 0,
            "kerneltrap: not from supervisor mode"
        );

        assert!(!interrupts::get(), "kerneltrap: interrupts enabled");

        let which_dev;

        // If we got exceptions in supervisor mode, or we got an interrupt from an unknown source,
        // it is fatal
        match scause.cause() {
            scause::Trap::Interrupt(intr)
                if {
                    which_dev = device_interrupt(intr);
                    which_dev.is_some()
                } => {}

            _ => {
                panic!(
                    "! kerneltrap scause=0x{:X} sepc=0x{:X} stval=0x{:X}",
                    scause.bits(),
                    sepc::read(),
                    stval::read()
                );
            }
        }

        // If we got a timer interrupt, give up the cpu for another process
        if Some(InterruptType::Timer) == which_dev && proc::current_proc_opt().is_some() {
            proc::r#yield();
        }

        // The yield() may have caused some traps to occur, so restore trap registers for use by
        // kernelvec.S's sepc instruction.
        sepc::write(sepc);
        sstatus::write(sstatus);
    }
}

/// Handles clock interrupts.
pub fn clock_intr() {
    let _lock = proc::lock_current_cpu();
    // # Safety: cpu is locked
    let hart = unsafe { proc::current_id() };

    if hart == 0 {
        let mut ticks = TICKS.lock();
        *ticks += 1;
        proc::wakeup_ticks(*ticks);
    }

    // Ask for the next timer interrupt.
    // This also clears the interrupt request.
    unsafe { stimecmp::write(time::read() + TIMEBASE_HZ / TICKS_PER_SEC) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterruptType {
    Device,
    Timer,
}

/// Checks if interrupt is from an external device or software timer.
fn device_interrupt(intr: scause::Interrupt) -> Option<InterruptType> {
    match intr {
        // Supervisor external interrupt via PLIC
        scause::Interrupt::SupervisorExternal => {
            let irq = plic::claim();

            match irq as usize {
                0 => {} // spurious interrupt from PLIC, ignore
                UART0_IRQ => uart::handle_interrupt(),
                VIRTIO0_IRQ => virtio_disk::handle_interrupt(),
                E1000_IRQ => e1000::handle_interrupt(),
                _ => println!("! unexpected interrupt irq = {}", irq),
            }

            if irq != 0 {
                plic::complete(irq);
            }

            Some(InterruptType::Device)
        }

        // Timer interrupt
        scause::Interrupt::SupervisorTimer => {
            clock_intr();
            Some(InterruptType::Timer)
        }

        // some other interrupt, we don't recognize
        _ => None,
    }
}

/// Initializes the trap handling code.
pub fn init() {
    // No work since lock is already initialized
    println!("trap init");
}

/// Sets up to take exceptions and traps while in the kernel.
///
/// # Safety
/// This function must be called only once per hart during system initialization.
pub unsafe fn init_hart() {
    unsafe { stvec::write(kernelvec as *const () as usize) };
}
