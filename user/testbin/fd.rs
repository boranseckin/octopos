#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::unlink;
use user::io::{NOFILE, close, pipe};
use user::process::{ExitStatus, fork, wait};

const O_CREATE_RW: usize = OpenFlag::CREATE | OpenFlag::READ_WRITE | OpenFlag::TRUNCATE;

/// try_clone (dup) creates a second fd that shares the same underlying file description.
/// Reads through either copy advance the shared offset, so consecutive reads from
/// the two copies produce non-overlapping slices of the file.
fn test_dup_shared_offset() {
    let mut file = File::open_with("/fd_dup_off", O_CREATE_RW).expect("create");
    file.write(b"abcdef").expect("write");
    file.close().expect("close");

    let mut file = File::open("/fd_dup_off").expect("open");
    let mut clone = file.try_clone().expect("dup");

    // Read first half through the original.
    let mut buf = [0; 3];
    let n = file.read(&mut buf).expect("read original");
    assert_eq!(n, 3, "first read byte count");
    assert_eq!(&buf, b"abc", "first read data");

    // The clone shares the offset, so it picks up from where the original left off.
    let n = clone.read(&mut buf).expect("read clone");
    assert_eq!(n, 3, "second read byte count");
    assert_eq!(&buf, b"def", "second read data");

    file.close().expect("close original");
    clone.close().expect("close clone");
    unlink("/fd_dup_off").expect("unlink");
}

/// A duped pipe write end keeps the pipe open. The reader only sees EOF once
/// every copy of the write end has been closed.
fn test_dup_pipe_write_end() {
    let (mut read_file, write_file) = pipe().expect("pipe");
    let mut write_file2 = write_file.try_clone().expect("dup write end");

    // Close the original write end — pipe is still alive via write_file2.
    write_file.close().expect("close original write end");

    // Writing through the remaining copy must still work.
    write_file2.write(b"hello").expect("write via dup");

    // Close the last write end — reader should now get EOF.
    write_file2.close().expect("close dup write end");

    let mut buf = [0; 8];
    let n = read_file.read(&mut buf).expect("read data");
    assert_eq!(n, 5, "read byte count");
    assert_eq!(&buf[..n], b"hello", "read data");

    let n = read_file.read(&mut buf).expect("read at eof");
    assert_eq!(n, 0, "must be EOF after all write ends closed");

    read_file.close().expect("close read end");
}

/// A forked child inherits the parent's open file descriptors and can read
/// from them without reopening.
fn test_fd_inheritance_across_fork() {
    let mut file = File::open_with("/fd_inherit", O_CREATE_RW).expect("create");
    file.write(b"inherited").expect("write");
    file.close().expect("close");

    let mut file = File::open("/fd_inherit").expect("open");

    if fork().expect("fork") == 0 {
        // Child: read from the inherited fd without any open() call.
        let mut buf = [0; 9];
        let n = file.read(&mut buf).expect("child read");
        let ok = n == 9 && &buf == b"inherited";
        file.close().expect("child close");
        exit(if ok { 0 } else { 1 });
    }

    file.close().expect("parent close");

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Exited(0),
        "child reported bad inherited read"
    );

    unlink("/fd_inherit").expect("unlink");
}

/// After a fork, the child inherits the parent's file description including its
/// read offset. Reading bytes in the parent before forking moves the offset
/// forward, so the child picks up from exactly that position rather than from
/// the start of the file.
fn test_fork_inherited_offset() {
    let mut file = File::open_with("/fd_shared_off", O_CREATE_RW).expect("create");
    file.write(b"ABCDEF").expect("write");
    file.close().expect("close");

    let mut file = File::open("/fd_shared_off").expect("open");

    // Advance offset to 3 in the parent before forking.
    let mut buf = [0; 3];
    let n = file.read(&mut buf).expect("parent pre-fork read");
    assert_eq!(n, 3);
    assert_eq!(&buf, b"ABC", "parent pre-fork data");

    if fork().expect("fork") == 0 {
        // The child inherits offset=3, so it should read the second half.
        let mut buf = [0; 3];
        let n = file.read(&mut buf).expect("child read");
        let ok = n == 3 && &buf == b"DEF";
        file.close().expect("child close");
        exit(if ok { 0 } else { 1 });
    }

    // Parent closes its copy and waits; the child still has a reference.
    file.close().expect("parent close");

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Exited(0),
        "child did not inherit correct offset"
    );

    unlink("/fd_shared_off").expect("unlink");
}

/// Opening files past the per-process limit (NOFILE) must return an error.
/// Dropping the files must free every slot again.
fn test_nofile_limit() {
    // Create a scratch file to open repeatedly.
    File::open_with("/fd_limit", O_CREATE_RW)
        .expect("create scratch")
        .close()
        .expect("close scratch");

    // Open until we hit the limit, keeping every file open.
    let mut files = Vec::new();

    loop {
        match File::open("/fd_limit") {
            Ok(file) => {
                assert!(files.len() < NOFILE, "opened more fds than NOFILE");
                files.push(file);
            }
            Err(e) => {
                assert_eq!(
                    e,
                    SysError::TooManyFiles,
                    "expected TooManyFiles, got {:?}",
                    e
                );
                break;
            }
        }
    }

    // 3 fds (stdin/stdout/stderr) are pre-occupied, so we expect to have
    // opened exactly NOFILE - 3 files before hitting the limit.
    assert_eq!(files.len(), NOFILE - 3, "must have opened NOFILE-3 files");

    // Dropping the files closes them, so opening one more must succeed again.
    drop(files);

    File::open("/fd_limit")
        .expect("open after drop must succeed")
        .close()
        .expect("close after drop");

    unlink("/fd_limit").expect("unlink scratch");
}

// Ownership tests for `File`. They rely on the kernel handing out the lowest free fd: an fd
// number that comes back on the next open was closed, and one that doesn't is still open.

/// Scratch file shared by the ownership tests, created by `main` and holding `OWN_DATA`.
const OWN_PATH: &str = "/fd_own";
const OWN_DATA: &[u8] = b"owned";

/// The fd the next open gets, i.e. the lowest free one. The probe is closed again on return.
fn next_fd() -> Fd {
    File::open(OWN_PATH).expect("open probe").as_fd()
}

/// Dropping a `File` closes its fd, so the number is free for the next open.
fn test_drop_closes() {
    let file = File::open(OWN_PATH).expect("open");
    let fd = file.as_fd();
    drop(file);

    assert_eq!(next_fd(), fd, "drop must close the fd");
}

/// `into_fd` gives up ownership without closing, which the xv6 redirection idiom relies on.
fn test_into_fd_keeps_open() {
    let fd = File::open(OWN_PATH).expect("open").into_fd();

    assert_ne!(next_fd(), fd, "into_fd must keep the fd open");
    close(fd).expect("the released fd must still be open");
}

/// An fd released with `into_fd` can be owned again with `from_fd`, and the new owner closes it.
fn test_from_fd_round_trip() {
    let fd = File::open(OWN_PATH).expect("open").into_fd();

    // SAFETY: into_fd gave up the only owner, and nothing else closes fd
    let file = unsafe { File::from_fd(fd) };
    drop(file);

    assert_eq!(next_fd(), fd, "the new owner must close on drop");
}

/// A clone is an independent owner: it keeps working after the original is dropped, and each
/// copy closes only its own fd.
fn test_clone_outlives_original() {
    let file = File::open(OWN_PATH).expect("open");
    let mut clone = file.try_clone().expect("dup");
    let (fd, clone_fd) = (file.as_fd(), clone.as_fd());

    drop(file);

    let mut buf = [0u8; 8];
    let n = clone.read(&mut buf).expect("read through clone");
    assert_eq!(
        &buf[..n],
        OWN_DATA,
        "clone must read after the original is dropped"
    );

    drop(clone);

    // Both numbers are free again, so two opens get them back in order.
    let first = File::open(OWN_PATH).expect("open first");
    let second = File::open(OWN_PATH).expect("open second");
    assert_eq!(
        (first.as_fd(), second.as_fd()),
        (fd, clone_fd),
        "dropping both copies must close both fds"
    );
}

/// Opening and dropping more files than the fd table holds only works if every drop closes.
fn test_drop_in_loop() {
    (0..2 * NOFILE).for_each(|i| {
        File::open(OWN_PATH).unwrap_or_else(|e| panic!("open {i}: {e:?}"));
    });
}

/// Fd tables are per process: a child dropping its inherited copy leaves the parent's open.
fn test_drop_in_child_keeps_parent_open() {
    let mut file = File::open(OWN_PATH).expect("open");

    if fork().expect("fork") == 0 {
        drop(file);
        exit(0);
    }

    let (_, status) = wait().expect("wait");
    assert_eq!(status, ExitStatus::Exited(0), "child failed");

    let mut buf = [0u8; 8];
    let n = file.read(&mut buf).expect("parent read after child drop");
    assert_eq!(&buf[..n], OWN_DATA, "parent's copy must stay open");
}

fn main(_args: Args) {
    test_dup_shared_offset();
    test_dup_pipe_write_end();
    test_fd_inheritance_across_fork();
    test_fork_inherited_offset();
    test_nofile_limit();

    let mut file = File::open_with(OWN_PATH, O_CREATE_RW).expect("create");
    file.write_all(OWN_DATA).expect("write");
    file.close().expect("close");

    test_drop_closes();
    test_into_fd_keeps_open();
    test_from_fd_round_trip();
    test_clone_outlives_original();
    test_drop_in_loop();
    test_drop_in_child_keeps_parent_open();

    unlink(OWN_PATH).expect("unlink");
}

user::entry!(main);
