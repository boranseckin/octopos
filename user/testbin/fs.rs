#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::{DIRSIZE, InodeType, Stat, chdir, link, mkdir, rename, unlink};
use user::io::{Whence, pipe, seek};
use user::process::{ExitStatus, exit, fork, wait};
use user::syscall::raw::{self, check};

/// Open for both reading and writing, creating the file if it doesn't exist.
const O_CREATE_RW: usize = OpenFlag::CREATE | OpenFlag::READ_WRITE | OpenFlag::TRUNCATE;

/// Create a file, write data, close it, reopen read-only, and verify the content.
fn test_create_write_read() {
    let mut file = File::open_with("/fs_rw", O_CREATE_RW).expect("create");
    let data = b"hello, octopos!";
    let n = file.write(data).expect("write");
    assert_eq!(n, data.len(), "write byte count");
    file.close().expect("close");

    let mut file = File::open("/fs_rw").expect("open rdonly");
    let mut buf = [0u8; 15];
    let n = file.read(&mut buf).expect("read");
    assert_eq!(n, data.len(), "read byte count");
    assert_eq!(&buf, data, "read data mismatch");
    file.close().expect("close");

    unlink("/fs_rw").expect("unlink");
}

/// Opening a nonexistent file without O_CREATE must return an error.
fn test_open_nonexistent() {
    assert_eq!(
        File::open("/fs_does_not_exist").err(),
        Some(SysError::NoEntry),
        "open nonexistent should fail"
    );
}

/// fstat on an open file must report the correct type, size, and nlink.
fn test_stat() {
    let mut file = File::open_with("/fs_stat", O_CREATE_RW).expect("create");
    file.write(b"hello").expect("write");

    let stat = file.stat().expect("fstat");
    assert_eq!(stat.typ, InodeType::FILE, "stat type");
    assert_eq!(stat.size, 5, "stat size");
    assert_eq!(stat.nlink, 1, "stat nlink");

    file.close().expect("close");
    unlink("/fs_stat").expect("unlink");
}

/// Reopening with O_TRUNCATE must reset the file to empty.
fn test_truncate() {
    let mut file = File::open_with("/fs_trunc", O_CREATE_RW).expect("create");
    file.write(b"some data").expect("write");
    file.close().expect("close");

    let file = File::create("/fs_trunc").expect("truncate open");
    file.close().expect("close after truncate");

    let mut file = File::open("/fs_trunc").expect("open after truncate");
    let mut buf = [0u8; 16];
    let n = file.read(&mut buf).expect("read");
    assert_eq!(n, 0, "file must be empty after truncate");
    file.close().expect("close");

    unlink("/fs_trunc").expect("unlink");
}

/// Creating a hard link increments nlink. Unlinking one name leaves the inode
/// reachable through the other, with nlink decremented back to 1.
fn test_link() {
    let mut file = File::open_with("/fs_link_a", O_CREATE_RW).expect("create");
    file.write(b"linked").expect("write");
    file.close().expect("close");

    link("/fs_link_a", "/fs_link_b").expect("link");

    // Both names should report nlink == 2.
    let file = File::open("/fs_link_b").expect("open link");
    let stat = file.stat().expect("fstat after link");
    assert_eq!(stat.nlink, 2, "nlink after link");
    file.close().expect("close");

    // Removing one name must not destroy the data.
    unlink("/fs_link_a").expect("unlink a");

    let mut file = File::open("/fs_link_b").expect("open b after unlink a");
    let stat = file.stat().expect("fstat after unlink a");
    assert_eq!(stat.nlink, 1, "nlink after unlink a");
    let mut buf = [0u8; 6];
    let n = file.read(&mut buf).expect("read via b");
    assert_eq!(n, 6, "read count");
    assert_eq!(&buf, b"linked", "data via b");
    file.close().expect("close");

    unlink("/fs_link_b").expect("unlink b");
}

/// mkdir creates a directory inode; a file can be created inside and later removed.
fn test_mkdir() {
    mkdir("/fs_dir").expect("mkdir");

    let dir = File::open("/fs_dir").expect("open dir");
    let stat = dir.stat().expect("fstat dir");
    assert_eq!(stat.typ, InodeType::DIRECTORY, "dir type");
    dir.close().expect("close dir");

    let mut file = File::open_with("/fs_dir/inner", O_CREATE_RW).expect("create file inside dir");
    file.write(b"inner").expect("write inner");
    file.close().expect("close inner");

    unlink("/fs_dir/inner").expect("unlink inner");
    unlink("/fs_dir").expect("unlink dir");
}

/// A second read at EOF must return 0 bytes.
fn test_read_eof() {
    let mut file = File::open_with("/fs_eof", O_CREATE_RW).expect("create");
    file.write(b"eof").expect("write");
    file.close().expect("close");

    let mut file = File::open("/fs_eof").expect("open");
    let mut buf = [0u8; 16];
    let n = file.read(&mut buf).expect("read");
    assert_eq!(n, 3, "first read");
    let n = file.read(&mut buf).expect("read at eof");
    assert_eq!(n, 0, "second read must be EOF");
    file.close().expect("close");

    unlink("/fs_eof").expect("unlink");
}

/// Writing to a read-only fd and reading from a write-only fd must both fail.
fn test_open_flags() {
    let mut file = File::open_with("/fs_flags", O_CREATE_RW).expect("create");
    file.write(b"content").expect("write");
    file.close().expect("close");

    let mut file = File::open("/fs_flags").expect("open rdonly");
    assert_eq!(
        file.write(b"nope"),
        Err(SysError::BadDescriptor),
        "write to rdonly must fail"
    );
    file.close().expect("close rdonly");

    let mut file = File::open_with("/fs_flags", OpenFlag::WRITE_ONLY).expect("open wronly");
    let mut buf = [0u8; 8];
    assert_eq!(
        file.read(&mut buf),
        Err(SysError::BadDescriptor),
        "read from wronly must fail"
    );
    file.close().expect("close wronly");

    unlink("/fs_flags").expect("unlink");
}

/// Unknown flag bits and an access mode of 3 are rejected before open has any effect.
fn test_open_invalid_flags() {
    // the access mode is a two-bit field, and 3 names no mode
    const MODE_BOTH: usize = OpenFlag::WRITE_ONLY | OpenFlag::READ_WRITE;
    // unassigned bits: next to the access mode, above the last flag, and the top bit
    const UNKNOWN: [usize; 3] = [0x004, 0x1000, 1 << 63];

    let mut file = File::open_with("/fs_badflags", O_CREATE_RW).expect("create");
    file.write(b"content").expect("write");
    file.close().expect("close");

    // TRUNCATE would empty the file if the flags were checked too late
    for bad in UNKNOWN.into_iter().chain([MODE_BOTH]) {
        for flags in [bad, bad | OpenFlag::TRUNCATE] {
            assert_eq!(
                File::open_with("/fs_badflags", flags).err(),
                Some(SysError::InvalidArgument),
                "flags {flags:#x} must be rejected"
            );
        }
    }

    let mut buf = [0u8; 16];
    let n = read_file("/fs_badflags", &mut buf);
    assert_eq!(&buf[..n], b"content", "rejected open must not truncate");
    unlink("/fs_badflags").expect("unlink");

    // the file is gone now, so CREATE would make a new one
    for bad in UNKNOWN.into_iter().chain([MODE_BOTH]) {
        assert_eq!(
            File::open_with("/fs_badflags", bad | OpenFlag::CREATE).err(),
            Some(SysError::InvalidArgument),
            "flags {bad:#x} with CREATE must be rejected"
        );
    }
    assert_eq!(
        File::open("/fs_badflags").err(),
        Some(SysError::NoEntry),
        "rejected open must not create the file"
    );
}

/// Read the whole file at `path` into `buf`, returning the number of bytes read.
fn read_file(path: &str, buf: &mut [u8]) -> usize {
    let mut file = File::open(path).expect("open for read_file");
    let mut total = 0;
    loop {
        let n = file.read(&mut buf[total..]).expect("read_file");
        if n == 0 {
            break;
        }
        total += n;
    }
    file.close().expect("close read_file");
    total
}

/// Writes through an O_APPEND fd go to the end of the existing content, not offset 0.
fn test_append() {
    let mut file = File::open_with("/fs_append", O_CREATE_RW).expect("create");
    file.write(b"abc").expect("write initial");
    file.close().expect("close");

    let mut file = File::append("/fs_append").expect("open append");
    file.write(b"def").expect("append 1");
    file.write(b"gh").expect("append 2");
    file.close().expect("close append");

    let mut buf = [0u8; 16];
    let n = read_file("/fs_append", &mut buf);
    assert_eq!(&buf[..n], b"abcdefgh", "append content");

    unlink("/fs_append").expect("unlink");
}

/// Two independent O_APPEND opens of the same file each have their own offset; every write must
/// still land at the current end instead of overwriting the other fd's data.
fn test_append_two_fds() {
    File::open_with("/fs_append2", O_CREATE_RW)
        .expect("create")
        .close()
        .expect("close");

    let mut a = File::append("/fs_append2").expect("open a");
    let mut b = File::append("/fs_append2").expect("open b");

    a.write(b"A1").expect("write a1");
    b.write(b"B1").expect("write b1");
    a.write(b"A2").expect("write a2");
    b.write(b"B2").expect("write b2");

    a.close().expect("close a");
    b.close().expect("close b");

    let mut buf = [0u8; 16];
    let n = read_file("/fs_append2", &mut buf);
    assert_eq!(&buf[..n], b"A1B1A2B2", "interleaved append content");

    unlink("/fs_append2").expect("unlink");
}

/// An O_APPEND fd must see growth from a non-append fd that extended the file after it was
/// opened, i.e. the end is computed at write time, not at open time.
fn test_append_after_external_growth() {
    let mut file = File::open_with("/fs_append3", O_CREATE_RW).expect("create");
    file.write(b"start").expect("write initial");

    let mut app = File::append("/fs_append3").expect("open append");

    // Extend the file through the plain fd after the append fd was opened.
    file.write(b"-more").expect("extend");
    file.close().expect("close plain");

    app.write(b"-end").expect("append");
    app.close().expect("close append");

    let mut buf = [0u8; 32];
    let n = read_file("/fs_append3", &mut buf);
    assert_eq!(&buf[..n], b"start-more-end", "append after growth");

    unlink("/fs_append3").expect("unlink");
}

/// An append larger than one log transaction is split into chunks in the kernel; all of it must
/// land contiguously after the existing content.
fn test_append_large() {
    const LEN: usize = 4096;

    let mut file = File::open_with("/fs_append4", O_CREATE_RW).expect("create");
    file.write(b"xyz").expect("write initial");
    file.close().expect("close");

    let mut data = vec![0u8; LEN];
    for (i, b) in data.iter_mut().enumerate() {
        *b = b'a' + (i % 26) as u8;
    }

    let mut file = File::append("/fs_append4").expect("open append");
    let n = file.write(&data).expect("large append");
    assert_eq!(n, LEN, "large append byte count");

    let stat = file.stat().expect("fstat");
    assert_eq!(stat.size as usize, 3 + LEN, "size after large append");
    file.close().expect("close append");

    let mut buf = vec![0u8; 3 + LEN];
    let n = read_file("/fs_append4", &mut buf);
    assert_eq!(n, 3 + LEN, "read back length");
    assert_eq!(&buf[..3], b"xyz", "prefix preserved");
    assert!(buf[3..] == data, "large append content");

    unlink("/fs_append4").expect("unlink");
}

/// Create `path` with `content` and return it opened read-write, positioned at the end.
fn create_with(path: &str, content: &[u8]) -> File {
    let mut file = File::open_with(path, O_CREATE_RW).expect("create");
    file.write(content).expect("write initial");
    file
}

/// Current offset of `file`, via seek(0, Current).
fn tell(file: &mut File) -> usize {
    file.seek(0, Whence::Current).expect("tell")
}

/// Seeking to the start rewinds the file so the content can be read again.
fn test_seek_start() {
    let mut file = create_with("/fs_seek1", b"hello world");

    assert_eq!(file.seek(0, Whence::Start), Ok(0), "rewind");
    let mut buf = [0u8; 16];
    let n = file.read(&mut buf).expect("read after rewind");
    assert_eq!(&buf[..n], b"hello world", "content after rewind");

    assert_eq!(file.seek(6, Whence::Start), Ok(6), "seek to 6");
    let n = file.read(&mut buf).expect("read from 6");
    assert_eq!(&buf[..n], b"world", "content from 6");

    file.close().expect("close");
    unlink("/fs_seek1").expect("unlink");
}

/// Current-relative seeks move forwards and backwards; seek(0, Current) reports the offset.
fn test_seek_current() {
    let mut file = create_with("/fs_seek2", b"hello world");
    file.seek(0, Whence::Start).expect("rewind");

    let mut buf = [0u8; 5];
    file.read(&mut buf).expect("read 5");
    assert_eq!(tell(&mut file), 5, "tell after reading 5");

    assert_eq!(file.seek(-3, Whence::Current), Ok(2), "back 3");
    let mut buf = [0u8; 3];
    file.read(&mut buf).expect("read 3");
    assert_eq!(&buf, b"llo", "content after back 3");

    assert_eq!(file.seek(1, Whence::Current), Ok(6), "forward 1");
    let mut buf = [0u8; 5];
    file.read(&mut buf).expect("read 5");
    assert_eq!(&buf, b"world", "content after forward 1");

    file.close().expect("close");
    unlink("/fs_seek2").expect("unlink");
}

/// End-relative seeks: offset 0 returns the size, negative offsets reach into the tail.
fn test_seek_end() {
    let mut file = create_with("/fs_seek3", b"hello world");
    file.seek(0, Whence::Start).expect("rewind");

    assert_eq!(
        file.seek(0, Whence::End),
        Ok(11),
        "seek(0, End) is the size"
    );

    assert_eq!(file.seek(-5, Whence::End), Ok(6), "seek(-5, End)");
    let mut buf = [0u8; 16];
    let n = file.read(&mut buf).expect("read tail");
    assert_eq!(&buf[..n], b"world", "tail content");

    file.close().expect("close");
    unlink("/fs_seek3").expect("unlink");
}

/// Seeks outside 0..=size fail with InvalidArgument and leave the offset unchanged. Seeking exactly
/// to the end is allowed and reads return EOF there.
fn test_seek_bounds() {
    let mut file = create_with("/fs_seek4", b"hello world");
    file.seek(4, Whence::Start).expect("seek to 4");

    let bad: &[(isize, Whence, &str)] = &[
        (-1, Whence::Start, "before start"),
        (12, Whence::Start, "past end from start"),
        (1, Whence::End, "past end from end"),
        (-12, Whence::End, "before start from end"),
        (-5, Whence::Current, "before start from current"),
        (8, Whence::Current, "past end from current"),
        // would truncate to 2 if the bound were checked after casting to u32
        ((1 << 32) + 2, Whence::Start, "u32 truncation"),
        // base + offset overflows isize
        (isize::MAX, Whence::Current, "isize overflow"),
        (isize::MIN, Whence::Start, "isize min"),
    ];

    for &(offset, whence, what) in bad {
        assert_eq!(
            file.seek(offset, whence),
            Err(SysError::InvalidArgument),
            "{}",
            what
        );
        assert_eq!(
            tell(&mut file),
            4,
            "offset unchanged after failed seek: {}",
            what
        );
    }

    assert_eq!(file.seek(11, Whence::Start), Ok(11), "seek exactly to end");
    let mut buf = [0u8; 4];
    assert_eq!(file.read(&mut buf), Ok(0), "read at end is EOF");

    file.close().expect("close");
    unlink("/fs_seek4").expect("unlink");
}

/// Writing after a seek overwrites in place; writing after seeking to the end extends the file.
fn test_seek_write() {
    let mut file = create_with("/fs_seek5", b"hello world");

    file.seek(6, Whence::Start).expect("seek to 6");
    file.write(b"WORLD").expect("overwrite");
    assert_eq!(tell(&mut file), 11, "offset after overwrite");

    file.seek(0, Whence::Start).expect("rewind");
    file.write(b"J").expect("overwrite first byte");

    file.seek(0, Whence::End).expect("seek to end");
    file.write(b"!").expect("extend");

    file.close().expect("close");

    let mut buf = [0u8; 16];
    let n = read_file("/fs_seek5", &mut buf);
    assert_eq!(&buf[..n], b"Jello WORLD!", "content after seeks and writes");

    unlink("/fs_seek5").expect("unlink");
}

/// On an O_APPEND fd, seek moves the read position but writes still go to the end.
fn test_seek_append() {
    create_with("/fs_seek6", b"abc").close().expect("close");

    let mut file =
        File::open_with("/fs_seek6", OpenFlag::READ_WRITE | OpenFlag::APPEND).expect("open append");

    file.seek(0, Whence::Start).expect("rewind");
    file.write(b"def").expect("append");
    assert_eq!(tell(&mut file), 6, "offset after append is the new end");

    file.seek(1, Whence::Start).expect("seek to 1");
    let mut buf = [0u8; 16];
    let n = file.read(&mut buf).expect("read from 1");
    assert_eq!(&buf[..n], b"bcdef", "read follows seek on append fd");

    file.close().expect("close");
    unlink("/fs_seek6").expect("unlink");
}

/// A cloned (dup'd) file shares the open file, so a seek through one moves the other.
fn test_seek_dup() {
    let mut file = create_with("/fs_seek7", b"hello world");
    let mut clone = file.try_clone().expect("dup");

    file.seek(3, Whence::Start).expect("seek through original");
    assert_eq!(tell(&mut clone), 3, "dup shares offset");

    clone.close().expect("close clone");
    file.close().expect("close");
    unlink("/fs_seek7").expect("unlink");
}

/// Pipes and devices have no position: seek fails with InvalidSeek.
fn test_seek_unseekable() {
    let (mut r, mut w) = pipe().expect("pipe");
    assert_eq!(
        r.seek(0, Whence::Start),
        Err(SysError::InvalidSeek),
        "pipe read end"
    );
    assert_eq!(
        w.seek(0, Whence::End),
        Err(SysError::InvalidSeek),
        "pipe write end"
    );
    r.close().expect("close r");
    w.close().expect("close w");

    // Nothing owns the console fds, so this goes through the raw call.
    assert_eq!(
        seek(Fd::STDIN, 0, Whence::Current),
        Err(SysError::InvalidSeek),
        "console device"
    );
}

/// An unknown whence fails with InvalidArgument; a bad fd is reported before a bad whence.
/// `Whence` cannot express either, so these go through the raw syscall.
fn test_seek_invalid_args() {
    let mut file = create_with("/fs_seek8", b"hello");

    assert_eq!(
        check(raw::seek(file.as_fd().as_raw(), 0, 3)),
        Err(SysError::InvalidArgument),
        "unknown whence"
    );
    assert_eq!(tell(&mut file), 5, "offset unchanged after unknown whence");

    file.close().expect("close");
    unlink("/fs_seek8").expect("unlink");

    assert_eq!(
        check(raw::seek(99, 0, 7)),
        Err(SysError::BadDescriptor),
        "bad fd checked before whence"
    );
}

/// A name of exactly DIRSIZE bytes works; one byte more is rejected by every path operation, also
/// in the middle of a path.
fn test_name_length() {
    let longest = format!("/{}", "n".repeat(DIRSIZE));
    let too_long = format!("/{}", "n".repeat(DIRSIZE + 1));
    let error = Some(SysError::NameTooLong);

    drop(create_with(&longest, b"long"));
    assert_content(&longest, b"long");

    assert_eq!(File::create(&too_long).err(), error, "create");
    assert_eq!(File::open(&too_long).err(), error, "open");
    assert_eq!(mkdir(&too_long).err(), error, "mkdir");
    assert_eq!(link(&longest, &too_long).err(), error, "link");
    assert_eq!(rename(&longest, &too_long).err(), error, "rename to");
    assert_eq!(rename(&too_long, "/fs_name").err(), error, "rename from");
    assert_eq!(unlink(&too_long).err(), error, "unlink");
    assert_eq!(
        File::open(&format!("{too_long}/file")).err(),
        error,
        "middle component"
    );

    assert_eq!(stat(&longest).nlink, 1, "failed link must be undone");
    unlink(&longest).expect("unlink");
}

/// Metadata of the file at `path`.
fn stat(path: &str) -> Stat {
    File::open(path)
        .expect("open for stat")
        .stat()
        .expect("stat")
}

/// Asserts that the file at `path` holds exactly `content`.
fn assert_content(path: &str, content: &[u8]) {
    let mut buf = [0u8; 32];
    let n = read_file(path, &mut buf);
    assert_eq!(&buf[..n], content, "content of {path}");
}

/// Asserts that nothing exists at `path`.
fn assert_missing(path: &str) {
    assert_eq!(
        File::open(path).err(),
        Some(SysError::NoEntry),
        "{path} must not exist"
    );
}

/// Renaming to a free name keeps the inode, its content and its link count.
fn test_rename() {
    drop(create_with("/fs_ren_a", b"rename"));
    let before = stat("/fs_ren_a");

    rename("/fs_ren_a", "/fs_ren_b").expect("rename");

    assert_missing("/fs_ren_a");
    assert_content("/fs_ren_b", b"rename");
    let after = stat("/fs_ren_b");
    assert_eq!(after.ino, before.ino, "same inode");
    assert_eq!(after.nlink, 1, "nlink");

    assert_eq!(
        rename("/fs_ren_a", "/fs_ren_b").err(),
        Some(SysError::NoEntry),
        "missing source"
    );
    assert_content("/fs_ren_b", b"rename");
    unlink("/fs_ren_b").expect("unlink");
}

/// The two paths may reach the same directory in different ways.
fn test_rename_paths() {
    mkdir("/fs_ren_p").expect("mkdir");
    chdir("/fs_ren_p").expect("chdir");
    drop(create_with("a", b"paths"));

    rename("a", "b").expect("relative to relative");
    assert_content("/fs_ren_p/b", b"paths");
    rename("b", "/fs_ren_p/c").expect("relative to absolute");
    assert_content("/fs_ren_p/c", b"paths");
    rename("/fs_ren_p/c", "../fs_ren_p/d").expect("absolute to relative");
    assert_content("/fs_ren_p/d", b"paths");

    unlink("d").expect("unlink");
    chdir("/").expect("chdir back");
    // fails with NotEmpty if a rename left an entry behind.
    unlink("/fs_ren_p").expect("unlink dir");
}

/// Renaming over a file replaces it. The old file stays readable while it is open.
fn test_rename_replace() {
    drop(create_with("/fs_ren_a", b"new"));
    drop(create_with("/fs_ren_b", b"old content"));
    let source = stat("/fs_ren_a");
    let mut replaced = File::open("/fs_ren_b").expect("open target");

    rename("/fs_ren_a", "/fs_ren_b").expect("rename");

    assert_missing("/fs_ren_a");
    assert_content("/fs_ren_b", b"new");
    assert_eq!(stat("/fs_ren_b").ino, source.ino, "source inode");
    assert_eq!(stat("/fs_ren_b").nlink, 1, "source nlink");

    let mut buf = [0u8; 32];
    let n = replaced.read(&mut buf).expect("read replaced");
    assert_eq!(&buf[..n], b"old content", "replaced file is still readable");
    assert_eq!(replaced.stat().expect("stat").nlink, 0, "replaced nlink");

    unlink("/fs_ren_b").expect("unlink");
}

/// Replacing one name of a hard linked file leaves its other name intact.
fn test_rename_replace_linked() {
    drop(create_with("/fs_ren_a", b"new"));
    drop(create_with("/fs_ren_b", b"old"));
    link("/fs_ren_b", "/fs_ren_c").expect("link");

    rename("/fs_ren_a", "/fs_ren_b").expect("rename");

    assert_content("/fs_ren_b", b"new");
    assert_content("/fs_ren_c", b"old");
    assert_eq!(stat("/fs_ren_c").nlink, 1, "nlink of the other name");

    unlink("/fs_ren_b").expect("unlink b");
    unlink("/fs_ren_c").expect("unlink c");
}

/// If both paths name the same inode, rename succeeds and changes nothing.
fn test_rename_same_inode() {
    drop(create_with("/fs_ren_a", b"same"));

    rename("/fs_ren_a", "/fs_ren_a").expect("same path");
    assert_content("/fs_ren_a", b"same");

    link("/fs_ren_a", "/fs_ren_b").expect("link");
    rename("/fs_ren_a", "/fs_ren_b").expect("hard links");
    assert_content("/fs_ren_a", b"same");
    assert_content("/fs_ren_b", b"same");
    assert_eq!(stat("/fs_ren_a").nlink, 2, "nlink");

    unlink("/fs_ren_a").expect("unlink a");
    unlink("/fs_ren_b").expect("unlink b");
}

/// A directory keeps its content when renamed, and can replace an empty directory, whose `..` then
/// no longer links to the parent.
fn test_rename_directory() {
    let parent_nlink = stat("/").nlink;
    mkdir("/fs_ren_a").expect("mkdir a");
    drop(create_with("/fs_ren_a/file", b"inside"));

    rename("/fs_ren_a", "/fs_ren_b").expect("rename to a free name");
    assert_missing("/fs_ren_a");
    assert_content("/fs_ren_b/file", b"inside");
    assert_eq!(stat("/").nlink, parent_nlink + 1, "parent nlink, renamed");

    mkdir("/fs_ren_c").expect("mkdir c");
    rename("/fs_ren_b", "/fs_ren_c").expect("replace an empty directory");
    assert_missing("/fs_ren_b");
    assert_content("/fs_ren_c/file", b"inside");
    assert_eq!(stat("/").nlink, parent_nlink + 1, "parent nlink, replaced");

    unlink("/fs_ren_c/file").expect("unlink file");
    unlink("/fs_ren_c").expect("unlink dir");
    assert_eq!(stat("/").nlink, parent_nlink, "parent nlink, removed");
}

/// Mismatched types, non-empty targets and dot names are rejected without changing anything.
fn test_rename_errors() {
    drop(create_with("/fs_ren_f", b"file"));
    mkdir("/fs_ren_d").expect("mkdir d");
    mkdir("/fs_ren_e").expect("mkdir e");
    drop(create_with("/fs_ren_e/file", b"inside"));

    for (old, new, error) in [
        ("/fs_ren_f", "/fs_ren_d", SysError::IsDirectory),
        ("/fs_ren_f", "/fs_ren_e", SysError::IsDirectory),
        ("/fs_ren_d", "/fs_ren_f", SysError::NotDirectory),
        ("/fs_ren_d", "/fs_ren_e", SysError::NotEmpty),
        ("/fs_ren_d/.", "/fs_ren_d/x", SysError::InvalidArgument),
        ("/fs_ren_d/..", "/fs_ren_d/x", SysError::InvalidArgument),
        ("/fs_ren_e/file", "/fs_ren_e/.", SysError::InvalidArgument),
        ("/fs_ren_e/file", "/fs_ren_e/..", SysError::InvalidArgument),
    ] {
        assert_eq!(rename(old, new).err(), Some(error), "{old} to {new}");
    }

    assert_content("/fs_ren_f", b"file");
    assert_content("/fs_ren_e/file", b"inside");
    assert_eq!(stat("/fs_ren_f").nlink, 1, "file nlink");
    assert_eq!(stat("/fs_ren_d").nlink, 1, "directory nlink");

    unlink("/fs_ren_e/file").expect("unlink file");
    unlink("/fs_ren_e").expect("unlink e");
    unlink("/fs_ren_d").expect("unlink d");
    unlink("/fs_ren_f").expect("unlink f");
}

/// Every replaced inode must be released. The inode table has 50 slots, so a leaked reference per
/// rename would exhaust it.
fn test_rename_releases_inodes() {
    drop(create_with("/fs_ren_b", b"first"));

    for _ in 0..60 {
        drop(create_with("/fs_ren_a", b"next"));
        rename("/fs_ren_a", "/fs_ren_b").expect("rename");
    }

    unlink("/fs_ren_b").expect("unlink");
}

/// Asserts that `..` of the directory at `path` is the directory at `parent`.
fn assert_parent(path: &str, parent: &str) {
    assert_eq!(
        stat(&format!("{path}/..")).ino,
        stat(parent).ino,
        "`..` of {path}"
    );
}

/// A file can move to another directory, whether the two are unrelated or one is above the other.
fn test_rename_across() {
    mkdir("/fs_ren_a").expect("mkdir a");
    mkdir("/fs_ren_a/sub").expect("mkdir a/sub");
    mkdir("/fs_ren_b").expect("mkdir b");
    drop(create_with("/fs_ren_a/file", b"moved"));
    let ino = stat("/fs_ren_a/file").ino;

    for (old, new) in [
        ("/fs_ren_a/file", "/fs_ren_b/file"),     // sideways
        ("/fs_ren_b/file", "/fs_ren_a/sub/file"), // sideways, to a different depth
        ("/fs_ren_a/sub/file", "/fs_ren_a/file"), // up
        ("/fs_ren_a/file", "/fs_ren_a/sub/file"), // down
    ] {
        rename(old, new).expect("rename");
        assert_missing(old);
        assert_content(new, b"moved");
        assert_eq!(stat(new).ino, ino, "same inode, {old} to {new}");
        assert_eq!(stat(new).nlink, 1, "file nlink, {old} to {new}");
    }

    // moving files does not change the links of directories
    assert_eq!(stat("/fs_ren_a").nlink, 2, "a nlink");
    assert_eq!(stat("/fs_ren_a/sub").nlink, 1, "a/sub nlink");
    assert_eq!(stat("/fs_ren_b").nlink, 1, "b nlink");

    drop(create_with("/fs_ren_b/file", b"replaced"));
    rename("/fs_ren_a/sub/file", "/fs_ren_b/file").expect("replace");
    assert_missing("/fs_ren_a/sub/file");
    assert_content("/fs_ren_b/file", b"moved");

    unlink("/fs_ren_b/file").expect("unlink file");
    unlink("/fs_ren_b").expect("unlink b");
    unlink("/fs_ren_a/sub").expect("unlink a/sub");
    unlink("/fs_ren_a").expect("unlink a");
}

/// A directory that changes parent takes its `..`, and the link that comes with it, along.
fn test_rename_across_directory() {
    let root_nlink = stat("/").nlink;
    mkdir("/fs_ren_a").expect("mkdir a");
    mkdir("/fs_ren_b").expect("mkdir b");
    mkdir("/fs_ren_a/dir").expect("mkdir dir");
    drop(create_with("/fs_ren_a/dir/file", b"inside"));

    rename("/fs_ren_a/dir", "/fs_ren_b/dir").expect("sideways");
    assert_missing("/fs_ren_a/dir");
    assert_content("/fs_ren_b/dir/file", b"inside");
    assert_parent("/fs_ren_b/dir", "/fs_ren_b");
    assert_parent("/fs_ren_a", "/");
    assert_eq!(stat("/fs_ren_a").nlink, 1, "a nlink, sideways");
    assert_eq!(stat("/fs_ren_b").nlink, 2, "b nlink, sideways");

    rename("/fs_ren_a", "/fs_ren_b/dir/a").expect("down");
    assert_missing("/fs_ren_a");
    assert_parent("/fs_ren_b/dir/a", "/fs_ren_b/dir");
    assert_eq!(stat("/").nlink, root_nlink + 1, "root nlink, down");
    assert_eq!(stat("/fs_ren_b/dir").nlink, 2, "dir nlink, down");

    rename("/fs_ren_b/dir/a", "/fs_ren_a").expect("up");
    assert_missing("/fs_ren_b/dir/a");
    assert_parent("/fs_ren_a", "/");
    assert_eq!(stat("/").nlink, root_nlink + 2, "root nlink, up");
    assert_eq!(stat("/fs_ren_b/dir").nlink, 1, "dir nlink, up");

    // the new parent loses the link of the replaced directory and gains the moved one's
    mkdir("/fs_ren_a/empty").expect("mkdir empty");
    rename("/fs_ren_b/dir", "/fs_ren_a/empty").expect("replace an empty directory");
    assert_missing("/fs_ren_b/dir");
    assert_content("/fs_ren_a/empty/file", b"inside");
    assert_parent("/fs_ren_a/empty", "/fs_ren_a");
    assert_eq!(stat("/fs_ren_a").nlink, 2, "a nlink, replaced");
    assert_eq!(stat("/fs_ren_b").nlink, 1, "b nlink, replaced");

    unlink("/fs_ren_a/empty/file").expect("unlink file");
    unlink("/fs_ren_a/empty").expect("unlink empty");
    unlink("/fs_ren_a").expect("unlink a");
    unlink("/fs_ren_b").expect("unlink b");
    assert_eq!(stat("/").nlink, root_nlink, "root nlink, removed");
}

/// A directory cannot move below itself or be replaced by something inside it. Each case runs more
/// often than the inode table has slots, so that a reference leaked by a failure is noticed.
fn test_rename_across_errors() {
    mkdir("/fs_ren_a").expect("mkdir a");
    mkdir("/fs_ren_a/b").expect("mkdir a/b");
    mkdir("/fs_ren_a/b/c").expect("mkdir a/b/c");
    drop(create_with("/fs_ren_a/b/file", b"inside"));
    mkdir("/fs_ren_d").expect("mkdir d");

    for (old, new, error) in [
        // into itself: directly, deeper, and over an existing directory
        ("/fs_ren_a", "/fs_ren_a/x", SysError::InvalidArgument),
        ("/fs_ren_a", "/fs_ren_a/b/x", SysError::InvalidArgument),
        ("/fs_ren_a", "/fs_ren_a/b/c", SysError::InvalidArgument),
        // over a directory that contains the source
        ("/fs_ren_a/b", "/fs_ren_a", SysError::NotEmpty),
        ("/fs_ren_a/b/c", "/fs_ren_a", SysError::NotEmpty),
        ("/fs_ren_a/b/file", "/fs_ren_a", SysError::NotEmpty),
        // unrelated parents
        ("/fs_ren_d", "/fs_ren_a/b", SysError::NotEmpty),
        ("/fs_ren_d", "/fs_ren_a/b/file", SysError::NotDirectory),
        ("/fs_ren_a/b/file", "/fs_ren_d", SysError::IsDirectory),
        ("/fs_ren_a/missing", "/fs_ren_d/x", SysError::NoEntry),
    ] {
        for _ in 0..60 {
            assert_eq!(rename(old, new).err(), Some(error), "{old} to {new}");
        }
    }

    assert_content("/fs_ren_a/b/file", b"inside");
    assert_parent("/fs_ren_a/b", "/fs_ren_a");
    assert_eq!(stat("/fs_ren_a").nlink, 2, "a nlink");
    assert_eq!(stat("/fs_ren_a/b").nlink, 2, "a/b nlink");
    assert_eq!(stat("/fs_ren_d").nlink, 1, "d nlink");

    unlink("/fs_ren_d").expect("unlink d");
    unlink("/fs_ren_a/b/file").expect("unlink file");
    unlink("/fs_ren_a/b/c").expect("unlink a/b/c");
    unlink("/fs_ren_a/b").expect("unlink a/b");
    unlink("/fs_ren_a").expect("unlink a");
}

/// Two processes that move files between the same directories in opposite directions must not
/// deadlock on the parents or lose a file.
fn test_rename_parallel() {
    mkdir("/fs_ren_a").expect("mkdir a");
    mkdir("/fs_ren_a/sub").expect("mkdir a/sub");
    drop(create_with("/fs_ren_a/x", b"x"));
    drop(create_with("/fs_ren_a/sub/y", b"y"));

    let moves = [
        ("/fs_ren_a/x", "/fs_ren_a/sub/x"),
        ("/fs_ren_a/sub/y", "/fs_ren_a/y"),
    ];

    for (home, away) in moves {
        if fork().expect("fork") == 0 {
            for _ in 0..100 {
                rename(home, away).expect("rename away");
                rename(away, home).expect("rename back");
            }
            exit(0);
        }
    }

    for _ in moves {
        let (_, status) = wait().expect("wait");
        assert_eq!(status, ExitStatus::Exited(0), "child status");
    }

    assert_content("/fs_ren_a/x", b"x");
    assert_content("/fs_ren_a/sub/y", b"y");

    unlink("/fs_ren_a/sub/y").expect("unlink y");
    unlink("/fs_ren_a/sub").expect("unlink a/sub");
    unlink("/fs_ren_a/x").expect("unlink x");
    unlink("/fs_ren_a").expect("unlink a");
}

/// Every lookup from a removed working directory must fail, including `.` and `..`, and nothing can
/// be created in it. When its parent is removed too, `..` names a freed inode, which used to panic
/// the kernel. The failures run more often than the inode table has slots, so that a reference
/// leaked by one is noticed.
fn test_removed_directory() {
    drop(create_with("/fs_rm_file", b"kept"));

    for remove_parent in [false, true] {
        mkdir("/fs_rm_a").expect("mkdir a");
        mkdir("/fs_rm_a/b").expect("mkdir a/b");
        chdir("/fs_rm_a/b").expect("chdir");

        unlink("/fs_rm_a/b").expect("unlink the working directory");
        if remove_parent {
            unlink("/fs_rm_a").expect("unlink its parent");
        }

        let missing = Some(SysError::NoEntry);
        for _ in 0..60 {
            assert_eq!(File::open(".").err(), missing, "open .");
            assert_eq!(File::open("..").err(), missing, "open ..");
            assert_eq!(chdir("..").err(), missing, "chdir ..");
            assert_eq!(File::create("file").err(), missing, "create");
            assert_eq!(mkdir("dir").err(), missing, "mkdir");
            assert_eq!(link("/fs_rm_file", "file").err(), missing, "link");
        }

        // absolute paths don't depend on the working directory
        assert_eq!(stat("/fs_rm_file").nlink, 1, "nlink after failed links");
        chdir("/").expect("chdir back");

        if !remove_parent {
            unlink("/fs_rm_a").expect("unlink a");
        }
    }

    unlink("/fs_rm_file").expect("unlink file");
}

fn main(_args: Args) {
    test_create_write_read();
    test_open_nonexistent();
    test_stat();
    test_truncate();
    test_link();
    test_mkdir();
    test_read_eof();
    test_open_flags();
    test_open_invalid_flags();
    test_append();
    test_append_two_fds();
    test_append_after_external_growth();
    test_append_large();
    test_seek_start();
    test_seek_current();
    test_seek_end();
    test_seek_bounds();
    test_seek_write();
    test_seek_append();
    test_seek_dup();
    test_seek_unseekable();
    test_seek_invalid_args();
    test_name_length();
    test_rename();
    test_rename_paths();
    test_rename_replace();
    test_rename_replace_linked();
    test_rename_same_inode();
    test_rename_directory();
    test_rename_errors();
    test_rename_releases_inodes();
    test_rename_across();
    test_rename_across_directory();
    test_rename_across_errors();
    test_rename_parallel();
    test_removed_directory();
}

user::entry!(main);
