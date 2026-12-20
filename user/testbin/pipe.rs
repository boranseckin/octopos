#![no_std]
#![no_main]

use user::prelude::*;

use user::io::pipe;
use user::process::{ExitStatus, KillCause, fork, wait};

/// Write data into the write end of a pipe, close it, then drain the read end and verify that every
/// byte arrives intact.
fn test_basic_read_write() {
    let (mut read_file, mut write_file) = pipe().expect("pipe");

    let data = b"pipe test data";
    let n = write_file.write(data).expect("write");
    assert_eq!(n, data.len(), "write byte count");
    write_file.close().expect("close write end");

    let mut buf = [0u8; 32];
    let n = read_file.read(&mut buf).expect("read");
    assert_eq!(n, data.len(), "read byte count");
    assert_eq!(&buf[..n], data, "pipe data mismatch");

    // After draining all data and the write end is closed, the next read must
    // return 0 (EOF) rather than blocking.
    let n = read_file.read(&mut buf).expect("read at eof");
    assert_eq!(n, 0, "read must return EOF when write end is closed");

    read_file.close().expect("close read end");
}

/// A read on an empty pipe whose write end is still open blocks until data arrives. We verify this
/// by writing from a child process and reading in the parent.
fn test_read_blocks_until_write() {
    let (mut read_file, mut write_file) = pipe().expect("pipe");

    if fork().expect("fork") == 0 {
        // Child: close the read end it inherited, then write a small message.
        read_file.close().expect("child close read");
        write_file.write(b"hello").expect("child write");
        write_file.close().expect("child close write");
        exit(0);
    }

    // Parent: close the write end so EOF is detectable once child exits.
    write_file.close().expect("parent close write");

    let mut buf = [0u8; 8];
    let n = read_file.read(&mut buf).expect("parent read");
    assert_eq!(n, 5, "parent read byte count");
    assert_eq!(&buf[..n], b"hello", "parent read data");

    let (_, status) = wait().expect("wait");
    assert_eq!(status, ExitStatus::Exited(0), "child did not exit cleanly");

    read_file.close().expect("parent close read");
}

/// Writing to a pipe whose read end has been closed kills the writer with `BrokenPipe`, as SIGPIPE
/// does on Linux. The write runs in a child, because it would kill the test itself.
fn test_write_to_closed_read_end() {
    let pid = fork().expect("fork");
    if pid == 0 {
        let (read_file, mut write_file) = pipe().expect("pipe");
        read_file.close().expect("close read end");

        // The write must not return; exit(0) below would report a missing kill.
        let _ = write_file.write(b"data");
        exit(0);
    }

    let (reaped, status) = wait().expect("wait");
    assert_eq!(reaped, pid, "reaped wrong child");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::BrokenPipe),
        "writer must be killed by a broken pipe"
    );
}

/// A writer blocked on a full pipe is killed with `BrokenPipe` when the reader closes, like
/// `producer | head` once head exits.
fn test_blocked_writer_reader_closes() {
    let (mut read_file, mut write_file) = pipe().expect("pipe");

    let pid = fork().expect("fork");
    if pid == 0 {
        read_file.close().expect("child close read");

        // Writes forever; the pipe fills, and the writer blocks until the reader goes away.
        // If the write returns an error instead, exit(0) reports the missing kill.
        let chunk = [b'x'; 64];
        while write_file.write(&chunk).is_ok() {}
        exit(0);
    }

    write_file.close().expect("parent close write");

    // Read a little, so the writer is known to be running, then leave.
    let mut buf = [0u8; 16];
    let n = read_file.read(&mut buf).expect("parent read");
    assert!(n > 0, "writer produced data");
    read_file.close().expect("parent close read");

    let (reaped, status) = wait().expect("wait");
    assert_eq!(reaped, pid, "reaped wrong child");
    assert_eq!(
        status,
        ExitStatus::Killed(KillCause::BrokenPipe),
        "blocked writer must be killed when the reader closes"
    );
}

/// Data flows correctly through a pipe when handed across a fork: the parent
/// writes, the child reads.
fn test_parent_writes_child_reads() {
    let (mut read_file, mut write_file) = pipe().expect("pipe");

    if fork().expect("fork") == 0 {
        // Child: close the write end it inherited, read, then verify.
        write_file.close().expect("child close write");
        let mut buf = [0u8; 16];
        let n = read_file.read(&mut buf).expect("child read");
        // Signal correctness through exit code: 0 = ok, 1 = mismatch.
        let ok = n == 7 && &buf[..n] == b"octopos";
        read_file.close().expect("child close read");
        exit(if ok { 0 } else { 1 });
    }

    // Parent: close the read end it no longer needs, write, then reap.
    read_file.close().expect("parent close read");
    write_file.write(b"octopos").expect("parent write");
    write_file.close().expect("parent close write");

    let (_, status) = wait().expect("wait");
    assert_eq!(
        status,
        ExitStatus::Exited(0),
        "child reported pipe data mismatch"
    );
}

/// Pipes can relay larger payloads that span multiple reads. We write 512 bytes
/// in one call and drain them in a loop, checking total byte count.
fn test_large_payload() {
    let (mut read_file, mut write_file) = pipe().expect("pipe");

    const LEN: usize = 512;
    let payload = [0xABu8; LEN];
    let n = write_file.write(&payload).expect("write large payload");
    assert_eq!(n, LEN, "write byte count for large payload");
    write_file.close().expect("close write end");

    let mut total = 0;
    let mut buf = [0u8; 64];
    loop {
        let n = read_file.read(&mut buf).expect("read chunk");
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            assert_eq!(b, 0xAB, "payload byte corrupted");
        }
        total += n;
    }
    assert_eq!(total, LEN, "total bytes received");

    read_file.close().expect("close read end");
}

fn main(_args: Args) {
    test_basic_read_write();
    test_read_blocks_until_write();
    test_write_to_closed_read_end();
    test_blocked_writer_reader_closes();
    test_parent_writes_child_reads();
    test_large_payload();
}

user::entry!(main);
