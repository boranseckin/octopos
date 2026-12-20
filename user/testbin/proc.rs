#![no_std]
#![no_main]

use user::prelude::*;

use user::io::pipe;
use user::process::{ExitStatus, KillCause, fork, getpid, kill, proc_get, sleep, wait};
use user::random::random;
use user::syscall::{Syscall, check, raw};

/// getpid must return a valid (non-zero) pid, and a forked child must receive a
/// different pid from its parent.
fn test_getpid() {
    let parent_pid = getpid();
    assert!(parent_pid > 0, "parent pid must be non-zero");

    if fork().expect("fork") == 0 {
        let child_pid = getpid();
        // Communicate the result through the exit code: exit(0) = pid was different.
        exit(if child_pid != parent_pid { 0 } else { 1 });
    }

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Exited(0),
        "child reported same pid as parent"
    );
}

/// wait() with no living children must return `NoChildren`.
fn test_wait_no_children() {
    assert_eq!(
        wait(),
        Err(SysError::NoChildren),
        "wait with no children must fail"
    );
}

/// Fork several children with known exit codes, collect them all with wait, and
/// verify that each code is received exactly once. This exercises multi-child
/// reaping regardless of scheduling order.
fn test_multiple_children() {
    const N: usize = 4;

    for i in 0..N {
        if fork().expect("fork") == 0 {
            exit(i + 1); // exit codes 1..=N
        }
    }

    // Collect N children; track which exit codes we've seen.
    let mut seen = [false; N + 1]; // index 0 unused; 1..=N are valid codes
    for _ in 0..N {
        let (_, status) = wait().expect("wait");
        let ExitStatus::Exited(code) = status else {
            panic!("child was killed: {:?}", status);
        };
        let code = usize::from(code);
        assert!((1..=N).contains(&code), "unexpected exit code {}", code);
        assert!(!seen[code], "duplicate exit code {}", code);
        seen[code] = true;
    }

    for (i, received) in seen.iter().enumerate().skip(1) {
        assert!(received, "exit code {} was never received", i);
    }
}

/// Forks a child that sleeps until it is killed, and returns once the child is running.
fn spawn_sleeper() -> usize {
    let (mut read_file, mut write_file) = pipe().expect("pipe");

    let pid = fork().expect("fork");
    if pid == 0 {
        // The child signals readiness by writing a byte, then sleeps indefinitely.
        read_file.close().expect("child close read");
        write_file.write(b"r").expect("child signal ready");
        write_file.close().expect("child close write");
        loop {
            sleep(100).ok(); // sleeps until killed
        }
    }

    // Parent waits for the ready signal, so the kill finds the child sleeping.
    write_file.close().expect("parent close write");
    let mut buf = [0; 1];
    read_file.read(&mut buf).expect("parent read ready signal");
    read_file.close().expect("parent close read");

    pid
}

/// Killing a child process must cause wait to return for that child, with the cause given.
fn test_kill() {
    let pid = spawn_sleeper();

    kill(pid, KillCause::Kill).expect("kill");

    let (reaped, status) = wait().expect("wait after kill");
    assert_eq!(reaped, pid, "reaped wrong pid");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::Kill),
        "killed child must report its cause"
    );
}

/// Issues the kill syscall with a full-width cause register, which `raw::kill` cannot express.
fn kill_wide(pid: usize, cause: usize) -> isize {
    let ret: isize;
    // SAFETY: an ecall with the kill syscall number has no effect on this process's memory.
    unsafe {
        core::arch::asm!(
            "ecall",
            in("a7") Syscall::Kill as usize,
            inlateout("a0") pid as isize => ret,
            in("a1") cause,
        );
    }
    ret
}

/// kill with a number that is not a `KillCause` must fail without touching the target.
fn test_kill_invalid_cause() {
    let pid = spawn_sleeper();

    // 0 (Linux's existence probe), and numbers between causes.
    for cause in [0, 1, 3, 8, 16, u8::MAX] {
        assert_eq!(
            check(raw::kill(pid, cause)),
            Err(SysError::InvalidArgument),
            "cause {cause} must be rejected"
        );
    }

    // 0x109 would become `Kill` (9) if the kernel truncated before validating.
    for cause in [0x109, usize::MAX] {
        assert_eq!(
            check(kill_wide(pid, cause)),
            Err(SysError::InvalidArgument),
            "cause {cause:#x} must be rejected"
        );
    }

    // The cause is validated before the pid, so a bad cause wins over a bad pid.
    assert_eq!(
        check(raw::kill(0, 0)),
        Err(SysError::InvalidArgument),
        "bad cause must be reported before bad pid"
    );

    // None of the rejected calls killed the child: the first cause wins, so a stray kill
    // would show up instead of `Terminate`.
    kill(pid, KillCause::Terminate).expect("kill");
    let (reaped, status) = wait().expect("wait after kill");
    assert_eq!(reaped, pid, "reaped wrong pid");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::Terminate),
        "rejected kills must not affect the child"
    );
}

/// kill on a pid that does not exist must return no process.
fn test_kill_invalid_pid() {
    assert_eq!(
        kill(0, KillCause::Kill),
        Err(SysError::NoProcess),
        "kill with invalid pid must fail"
    );

    assert_eq!(
        kill(usize::MAX, KillCause::Kill),
        Err(SysError::NoProcess),
        "kill with invalid pid must fail"
    );
}

/// kill on a kernel thread must return not permitted.
fn test_kill_kernel_thread() {
    let kernel_proc = (0..)
        .map_while(|i| proc_get(i).ok()) // Err(NoEntry) past the last slot ends the scan
        .flatten() // skip unused slots (None)
        .find(|p| p.kernel)
        .expect("a kernel thread such as [net] exists");

    assert_eq!(
        kill(kernel_proc.pid as usize, KillCause::Kill),
        Err(SysError::NotPermitted),
        "killing kernel thread must fail"
    )
}

/// A process can wait for a grandchild via its direct child only. Once the child
/// exits, the parent's wait returns and the grandchild is re-parented to init.
/// This verifies that wait does not block on processes it did not fork.
fn test_wait_only_own_children() {
    let pid = fork().expect("fork");
    if pid == 0 {
        // Grandchild: exit immediately.
        let grandchild = fork().expect("grandchild fork");
        if grandchild == 0 {
            exit(0);
        }
        // Child: do NOT wait for the grandchild; exit straight away.
        // The grandchild will be re-parented to init.
        exit(0);
    }

    // Parent: wait for the direct child only.
    let (reaped, status) = wait().expect("wait");
    assert_eq!(reaped, pid, "reaped wrong pid");
    assert_eq!(status, ExitStatus::Exited(0), "child exit code");

    // A second wait must fail because the parent has no more direct children.
    assert_eq!(
        wait(),
        Err(SysError::NoChildren),
        "wait with no children must fail"
    );
}

/// Wait for a child with a bad address for exit code, then wait again with a good address.
/// First wait should fail and not reap the child, and the second wait should succeed.
fn test_wait_with_bad_addr() {
    let magic = 7;

    let pid = fork().expect("fork");
    if pid == 0 {
        // Child: exit with a known exit code.
        exit(magic);
    }

    // Parent: wait for the child with bad address (MAXVA)
    assert_eq!(
        check(raw::wait((1usize << 32) as *mut _)),
        Err(SysError::BadAddress)
    );

    // non-null but invalid address
    assert_eq!(
        check(raw::wait(core::ptr::dangling_mut())),
        Err(SysError::BadAddress)
    );

    // wait for the child with good address.
    let (p, status) = wait().expect("wait");
    assert_eq!(p, pid);
    assert_eq!(status, ExitStatus::Exited(magic as u8));
}

/// random fills every byte of a buffer that spans several of the kernel's 256-byte chunks.
fn test_random_spans_chunks() {
    const LEN: usize = 1000; // three full chunks and a partial one

    let mut buf = [0u8; LEN];
    random(&mut buf).expect("random");

    // a 64-byte run of zeros from a working RNG is vanishingly unlikely
    for (i, block) in buf.chunks(64).enumerate() {
        assert!(
            block.iter().any(|&b| b != 0),
            "bytes {}..{} were never filled",
            i * 64,
            i * 64 + block.len()
        );
    }
}

/// Two calls give different bytes, so random isn't returning a fixed buffer.
fn test_random_differs() {
    let mut a = [0u8; 32];
    let mut b = [0u8; 32];
    random(&mut a).expect("random");
    random(&mut b).expect("random");
    assert_ne!(a, b, "two random buffers must differ");
}

/// A huge length at an invalid address fails cleanly instead of allocating for it.
/// Before chunking, this panicked the kernel.
fn test_random_huge_length() {
    // user programs are linked at 0, so a low address would be our own code. MAXVA (1 << 38) is
    // past the end of every user address space, so the kernel rejects it before writing.
    const PAST_MAXVA: usize = 1 << 38;
    let ret = raw::random(PAST_MAXVA as *mut u8, 1 << 40);
    assert!(ret < 0, "random into an unmapped address must fail");
    assert_eq!(
        SysError::from_code((-ret) as u16),
        SysError::BadAddress,
        "error for an unmapped address"
    );

    // and the kernel is still fine
    let mut buf = [0u8; 16];
    random(&mut buf).expect("random after a failed call");
}

// An illegal instruction kills the process.
fn test_illegal_instruction() {
    let pid = fork().expect("fork");
    if pid == 0 {
        // SAFETY: unimp is an unimplemented instruction that should raise an exception.
        unsafe { core::arch::asm!("unimp") };

        // should be killed before this exit
        exit(0);
    }

    let (reaped, status) = wait().expect("wait");
    assert_eq!(reaped, pid, "reaped wrong child");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::IllegalInstruction),
        "kernel kill cause"
    );
}

/// Jumping to an unmaped address raises an instruction page fault.
fn test_instruction_page_fault() {
    // Below MAXVA (1 << 38), but far above binary's size, so it's a page-table miss.
    const UNMAPPED: usize = core::hint::black_box(1 << 32);

    let pid = fork().expect("fork");
    if pid == 0 {
        // SAFETY: the targe is intentionally unmapped.
        let jump = unsafe { core::mem::transmute::<usize, extern "C" fn()>(UNMAPPED) };
        jump();

        // should be killed before this exit
        exit(0);
    }

    let (reaped, status) = wait().expect("wait");
    assert_eq!(reaped, pid, "reaped wrong child");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::SegmentationFault),
        "kernel kill cause"
    );
}

fn main(_args: Args) {
    test_getpid();
    test_wait_no_children();
    test_multiple_children();
    test_kill();
    test_kill_invalid_cause();
    test_kill_invalid_pid();
    test_kill_kernel_thread();
    test_wait_only_own_children();
    test_wait_with_bad_addr();
    test_random_spans_chunks();
    test_random_differs();
    test_random_huge_length();
    test_illegal_instruction();
    test_instruction_page_fault();
}

user::entry!(main);
