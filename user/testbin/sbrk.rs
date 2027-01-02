#![no_std]
#![no_main]

use user::prelude::*;

use user::io::pipe;
use user::process::{ExitStatus, KillCause, fork, sbrk, wait};

/// Memory covered by one last-level page table.
const REGION: usize = 0x20_0000;

fn test_grow() {
    let base = sbrk(0x1000).expect("grow");
    unsafe {
        *(base as *mut u8) = 0x42;
        assert_eq!(*(base as *mut u8), 0x42);
    }
}

/// Writing one byte past the grown region should kill the process.
fn test_beyond_grow() {
    let base = sbrk(0x1000).expect("grow");

    if fork().expect("fork") == 0 {
        unsafe { *((base + 0x1000) as *mut u8) = 0x42 };
        unreachable!("write beyond grow");
    }

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::SegmentationFault),
        "child was not killed correctly"
    );
}

fn test_multi_page_grow() {
    let base = sbrk(4 * 0x1000).expect("grow 4 pages");
    for i in 0..4 {
        unsafe {
            *((base + i * 0x1000) as *mut u8) = i as u8;
            assert_eq!(*((base + i * 0x1000) as *mut u8), i as u8);
        }
    }
}

/// Shrinking a page that was never touched, then writing to it, should kill the process.
fn test_shrink_untouched() {
    let base = sbrk(0x1000).expect("grow");

    if fork().expect("fork") == 0 {
        sbrk(-0x1000).expect("shrink");
        unsafe { *(base as *mut u8) = 0x42 };
        unreachable!("write beyond untouched shrink");
    }

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::SegmentationFault),
        "child was not killed correctly"
    );
}

/// Shrinking a page that was previously written to, then writing to it again, should kill the process.
fn test_shrink_touched() {
    let base = sbrk(0x1000).expect("grow");

    if fork().expect("fork") == 0 {
        unsafe { *(base as *mut u8) = 0x42 };
        sbrk(-0x1000).expect("shrink");
        unsafe { *(base as *mut u8) = 0x42 };
        unreachable!("write beyond touched shrink");
    }

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::SegmentationFault),
        "child was not killed correctly"
    );
}

/// After shrinking multiple pages, writing into any of the removed pages should kill the process.
fn test_multi_page_shrink() {
    let base = sbrk(4 * 0x1000).expect("grow 4 pages");

    if fork().expect("fork") == 0 {
        unsafe { *((base + 3 * 0x1000) as *mut u8) = 0x42 };
        sbrk(-4 * 0x1000).expect("shrink 4 pages");
        unsafe { *((base + 2 * 0x1000) as *mut u8) = 0x42 };
        unreachable!("write beyond multi-page shrink");
    }

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::SegmentationFault),
        "child was not killed correctly"
    );
}

/// The first access to a region that has no page table yet should allocate the page, whether it
/// comes from the program or from the kernel on its behalf.
fn test_untouched_regions() {
    let base = sbrk(5 * REGION as isize).expect("grow 5 regions");

    if fork().expect("fork") == 0 {
        // the heap may already have a page table for the region that `base` is in, so skip that one
        let page = |region: usize| (base + region * REGION) as *mut u8;

        unsafe {
            assert_eq!(*page(1), 0, "new page is not zeroed");
            *page(2) = 0x42;
            assert_eq!(*page(2), 0x42);
        }

        let (mut reader, mut writer) = pipe().expect("pipe");

        let source = unsafe { core::slice::from_raw_parts(page(3), 1) };
        assert_eq!(writer.write(source), Ok(1), "kernel read of a new page");

        let target = unsafe { core::slice::from_raw_parts_mut(page(4), 1) };
        writer.write_all(&[0x43]).expect("write to pipe");
        assert_eq!(reader.read(target), Ok(1), "kernel write to a new page");
        assert_eq!(target[0], 0, "new page is not zeroed");
        assert_eq!(reader.read(target), Ok(1));
        assert_eq!(target[0], 0x43);

        exit(0);
    }

    let (_, status) = wait().expect("wait");
    assert_eq!(status, ExitStatus::Exited(0), "child did not exit cleanly");
}

/// Growing indefinitely should eventually exhaust memory and kill the process.
fn test_oom() {
    if fork().expect("fork") == 0 {
        loop {
            let base = sbrk(0x1000).expect("grow");
            unsafe {
                *(base as *mut u8) = 0x42;
                assert_eq!(*(base as *mut u8), 0x42);
            }
        }
    }

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::SegmentationFault),
        "child was not killed correctly"
    );
}

/// Growing into the trapframe and trampoline should fail and leave the size alone.
/// Otherwise, shrinking again would free the trampoline.
fn test_grow_limit() {
    const TRAPFRAME: usize = (1 << 38) - 2 * 0x1000;

    let size = sbrk(0).expect("size");
    let room = (TRAPFRAME - size) as isize;

    assert_eq!(
        sbrk(room + 1),
        Err(SysError::OutOfMemory),
        "grew into the trapframe"
    );
    assert_eq!(
        sbrk(isize::MAX),
        Err(SysError::OutOfMemory),
        "grew past the address space"
    );
    assert_eq!(sbrk(0), Ok(size), "failed growth changed the size");

    sbrk(room).expect("grow up to the trapframe");
    assert_eq!(
        sbrk(1),
        Err(SysError::OutOfMemory),
        "grew into the trapframe"
    );
    sbrk(-room).expect("shrink back");
}

/// Shrinking by more than the process has should fail, even by the most negative value.
fn test_shrink_limit() {
    let size = sbrk(0).expect("size");

    assert_eq!(sbrk(-(size as isize) - 1), Err(SysError::InvalidArgument));
    assert_eq!(sbrk(isize::MIN), Err(SysError::InvalidArgument));
    assert_eq!(sbrk(0), Ok(size), "failed shrink changed the size");
}

fn main(_args: Args) {
    test_grow();
    test_beyond_grow();
    test_grow_limit();
    test_multi_page_grow();
    test_shrink_touched();
    test_shrink_untouched();
    test_multi_page_shrink();
    test_shrink_limit();
    test_untouched_regions();
    test_oom();
}

user::entry!(main);
