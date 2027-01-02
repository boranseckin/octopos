#![no_std]
#![no_main]

use user::prelude::*;

use user::io::pipe;
use user::process::{ExitStatus, KillCause, fork, grow, grow_eager, wait};

/// Memory covered by one last-level page table.
const REGION: usize = 0x20_0000;

fn test_grow() {
    let base = grow(0x1000).expect("grow");
    unsafe {
        *(base as *mut u8) = 0x42;
        assert_eq!(*(base as *mut u8), 0x42);
    }
}

/// Writing one byte past the grown region should kill the process.
fn test_beyond_grow() {
    let base = grow(0x1000).expect("grow");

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
    let base = grow(4 * 0x1000).expect("grow 4 pages");
    for i in 0..4 {
        unsafe {
            *((base + i * 0x1000) as *mut u8) = i as u8;
            assert_eq!(*((base + i * 0x1000) as *mut u8), i as u8);
        }
    }
}

/// Shrinking a page that was never touched, then writing to it, should kill the process.
fn test_shrink_untouched() {
    let base = grow(0x1000).expect("grow");

    if fork().expect("fork") == 0 {
        grow(-0x1000).expect("shrink");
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
    let base = grow(0x1000).expect("grow");

    if fork().expect("fork") == 0 {
        unsafe { *(base as *mut u8) = 0x42 };
        grow(-0x1000).expect("shrink");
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
    let base = grow(4 * 0x1000).expect("grow 4 pages");

    if fork().expect("fork") == 0 {
        unsafe { *((base + 3 * 0x1000) as *mut u8) = 0x42 };
        grow(-4 * 0x1000).expect("shrink 4 pages");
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
    let base = grow(5 * REGION as isize).expect("grow 5 regions");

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
            let base = grow(0x1000).expect("grow");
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

    let size = grow(0).expect("size");
    let room = (TRAPFRAME - size) as isize;

    assert_eq!(
        grow(room + 1),
        Err(SysError::OutOfMemory),
        "grew into the trapframe"
    );
    assert_eq!(
        grow(isize::MAX),
        Err(SysError::OutOfMemory),
        "grew past the address space"
    );
    assert_eq!(grow(0), Ok(size), "failed growth changed the size");

    grow(room).expect("grow up to the trapframe");
    assert_eq!(
        grow(1),
        Err(SysError::OutOfMemory),
        "grew into the trapframe"
    );
    grow(-room).expect("shrink back");
}

/// Shrinking by more than the process has should fail, even by the most negative value.
fn test_shrink_limit() {
    let size = grow(0).expect("size");

    assert_eq!(grow(-(size as isize) - 1), Err(SysError::InvalidArgument));
    assert_eq!(grow(isize::MIN), Err(SysError::InvalidArgument));
    assert_eq!(grow(0), Ok(size), "failed shrink changed the size");
}

/// Eagerly grown pages should be zeroed and writable.
fn test_eager_grow() {
    const SIZE: usize = 4 * 0x1000;

    let base = grow_eager(SIZE as isize).expect("grow 4 pages");
    let pages = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, SIZE) };

    assert!(pages.iter().all(|&b| b == 0), "new pages are not zeroed");
    pages.fill(0x42);
    assert!(pages.iter().all(|&b| b == 0x42), "pages lost a write");

    grow(-(SIZE as isize)).expect("shrink");
}

/// Eager growth should have the same limits as lazy growth.
fn test_eager_limit() {
    let size = grow(0).expect("size");

    assert_eq!(grow_eager(isize::MAX), Err(SysError::OutOfMemory));
    assert_eq!(grow_eager(isize::MIN), Err(SysError::InvalidArgument));
    assert_eq!(grow(0), Ok(size), "failed growth changed the size");
}

/// Running out of memory during eager growth should fail instead of killing the process, leave the
/// size alone and give back every page it took.
fn test_eager_oom() {
    /// More than the 128 MiB of RAM.
    const TOO_LARGE: isize = 256 << 20;
    /// More than half of RAM, so it only fits if the failed growth gave its pages back.
    const MOST: isize = 80 << 20;

    let size = grow(0).expect("size");

    for _ in 0..2 {
        assert_eq!(grow_eager(TOO_LARGE), Err(SysError::OutOfMemory));
        assert_eq!(grow(0), Ok(size), "failed growth changed the size");

        assert_eq!(grow_eager(MOST), Ok(size), "failed growth leaked pages");
        grow(-MOST).expect("shrink");
    }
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
    test_eager_grow();
    test_eager_limit();
    test_eager_oom();
    test_oom();
}

user::entry!(main);
