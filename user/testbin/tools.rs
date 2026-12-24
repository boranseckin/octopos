#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::unlink;
use user::io::{close, pipe};
use user::process::{ExitStatus, exec, fork, wait};

/// Collects a program's stderr. A file rather than a second pipe, so that one reader is enough.
const STDERR_PATH: &str = "/tools_stderr";

const FILE_A: &str = "/tools_a";
const FILE_B: &str = "/tools_b";
const MISSING: &str = "/tools_missing";

/// More than `BufReader` holds at once, so a line of this length spans several reads.
const LONG_LINE: usize = 5000;

struct Output {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: ExitStatus,
}

fn read_all(mut src: impl Read) -> Vec<u8> {
    let mut data = vec![];
    let mut chunk = [0u8; 512];

    loop {
        match src.read(&mut chunk).expect("read output") {
            0 => return data,
            n => data.extend_from_slice(&chunk[..n]),
        }
    }
}

fn write_file(path: &str, data: &[u8]) {
    let mut file = File::create(path).expect("create input file");
    file.write_all(data).expect("write input file");
}

/// Makes `file` the lowest free descriptor, after closing `target` to free it.
fn redirect(target: Fd, file: File) {
    close(target).expect("close standard stream");
    let fd = file.try_clone().expect("duplicate descriptor").into_fd();
    assert_eq!(fd.as_raw(), target.as_raw(), "redirected to the wrong fd");
}

/// Runs the program `argv[0]` with `input` on its stdin, and collects what it prints.
fn run(argv: &[&str], input: &[u8]) -> Output {
    let (stdin_read, mut stdin_write) = pipe().expect("stdin pipe");
    let (stdout_read, stdout_write) = pipe().expect("stdout pipe");

    let program = fork().expect("fork program");
    if program == 0 {
        // the program would never see the end of its own stdin with this open.
        drop(stdin_write);
        drop(stdout_read);

        let stderr = File::create(STDERR_PATH).expect("create stderr file");
        redirect(Fd::STDIN, stdin_read);
        redirect(Fd::STDOUT, stdout_write);
        redirect(Fd::STDERR, stderr);

        exec(&format!("/{}", argv[0]), argv);
        exit(127);
    }

    // A separate process writes the input. If this one did, both sides could block on a full pipe.
    // It is killed by the broken pipe if the program stops reading early, so its status is ignored.
    if fork().expect("fork writer") == 0 {
        drop(stdin_read);
        drop(stdout_read);
        drop(stdout_write);
        stdin_write.write_all(input).expect("write input");
        exit(0);
    }

    drop(stdin_read);
    drop(stdin_write);
    drop(stdout_write);

    let stdout = read_all(stdout_read);

    let exits = [wait().expect("wait"), wait().expect("wait")];
    let (_, status) = exits
        .into_iter()
        .find(|(pid, _)| *pid == program)
        .expect("program is one of the two children");

    let stderr = read_all(File::open(STDERR_PATH).expect("open stderr file"));
    unlink(STDERR_PATH).expect("unlink stderr file");

    Output {
        stdout,
        stderr,
        status,
    }
}

/// Checks a run that prints exactly `stdout`, nothing on stderr, and exits with `code`.
fn check(argv: &[&str], input: &[u8], stdout: &[u8], code: u8) {
    let output = run(argv, input);

    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(stdout),
        "stdout of {argv:?}"
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "",
        "stderr of {argv:?}"
    );
    assert_eq!(
        output.status,
        ExitStatus::Exited(code),
        "status of {argv:?}"
    );
}

/// Checks a run that prints exactly `stdout` and an error starting with `error`, and exits with
/// `code`.
fn check_error(argv: &[&str], stdout: &[u8], error: &str, code: u8) {
    let output = run(argv, b"");
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(stdout),
        "stdout of {argv:?}"
    );
    assert!(
        stderr.starts_with(error),
        "stderr of {argv:?} is {stderr:?}, expected {error:?}"
    );
    assert_eq!(
        output.status,
        ExitStatus::Exited(code),
        "status of {argv:?}"
    );
}

/// Each case is a pattern, a line, and whether they match.
fn test_grep_patterns() {
    let cases = [
        // plain text matches anywhere
        ("b", "abc", true),
        ("abc", "ab", false),
        ("", "abc", true),
        ("", "", true),
        // anchors
        ("^ab", "abc", true),
        ("^b", "abc", false),
        ("bc$", "abc", true),
        ("b$", "abc", false),
        ("^abc$", "abc", true),
        ("^$", "", true),
        ("^$", "a", false),
        ("$", "abc", true),
        // only special at the very start or end
        ("a^b", "a^b", true),
        ("a$b", "a$b", true),
        // any byte, but not none
        ("a.c", "abc", true),
        ("a.c", "ac", false),
        // repetition
        ("ab*c", "ac", true),
        ("ab*c", "abbbc", true),
        ("ab*c", "adc", false),
        ("x*", "", true),
        ("^x*$", "xxy", false),
        ("^a.*c$", "abcbc", true),
        ("^a.*c$", "abcb", false),
        // the repeated byte is also what follows
        ("^a*ab$", "aaab", true),
        ("^a*a$", "a", true),
    ];

    for (pattern, line, matches) in cases {
        let line = format!("{line}\n");
        let (stdout, code) = if matches { (line.as_str(), 0) } else { ("", 1) };
        check(&["grep", pattern], line.as_bytes(), stdout.as_bytes(), code);
    }
}

fn test_grep_lines() {
    check(&["grep", "o"], b"one\nsix\ntwo\n", b"one\ntwo\n", 0);
    check(&["grep", "o"], b"", b"", 1);

    // a missing final newline is added, and does not hide the end of the line
    check(&["grep", "o$"], b"one\ntwo", b"two\n", 0);

    let mut long = vec![b'a'; LONG_LINE];
    long.extend_from_slice(b"b\n");
    check(&["grep", "ab$"], &long, &long, 0);
}

fn test_grep_files() {
    write_file(FILE_A, b"one\ntwo\n");
    write_file(FILE_B, b"two\nsix\n");

    check(&["grep", "two", FILE_A], b"", b"two\n", 0);

    // with several files, each one's matches are listed once under its name
    check(
        &["grep", "o", FILE_A, FILE_B],
        b"",
        b"/tools_a:\none\ntwo\n/tools_b:\ntwo\n",
        0,
    );
    check(
        &["grep", "two", FILE_A, FILE_B],
        b"",
        b"/tools_a:\ntwo\n/tools_b:\ntwo\n",
        0,
    );
    // one file is enough for a match
    check(
        &["grep", "six", FILE_A, FILE_B],
        b"",
        b"/tools_b:\nsix\n",
        0,
    );

    // an error wins over a match, but the other files are still searched
    check_error(
        &["grep", "two", MISSING, FILE_A],
        b"/tools_a:\ntwo\n",
        "grep: ",
        2,
    );
    check_error(&["grep"], b"", "usage: grep", 2);

    unlink(FILE_A).expect("unlink");
    unlink(FILE_B).expect("unlink");
}

fn test_head() {
    let input = b"1\n2\n3\n4\n5\n6\n7";

    check(&["head"], input, b"1\n2\n3\n4\n5\n", 0);
    check(&["head", "-n", "2"], input, b"1\n2\n", 0);
    check(&["head", "-n", "0"], input, b"", 0);
    check(&["head", "-n", "99"], input, input, 0);
    check(&["head"], b"", b"", 0);

    // a line longer than one read counts once
    let mut long = vec![b'a'; LONG_LINE];
    long.push(b'\n');
    let first = long.clone();
    long.extend_from_slice(b"b\n");
    check(&["head", "-n", "1"], &long, &first, 0);
}

fn test_tail() {
    let input = b"1\n2\n3\n4\n5\n6\n7";

    check(&["tail"], input, b"3\n4\n5\n6\n7", 0);
    check(&["tail", "-n", "2"], input, b"6\n7", 0);
    check(&["tail", "-n", "0"], input, b"", 0);
    check(&["tail", "-n", "99"], input, input, 0);
    check(&["tail"], b"", b"", 0);

    // the last line starts in one read and ends in another
    let mut long = b"1\n".to_vec();
    let start = long.len();
    long.resize(start + LONG_LINE, b'a');
    long.push(b'\n');
    check(&["tail", "-n", "1"], &long, &long[start..], 0);
}

/// `head` and `tail` take the same arguments.
fn test_head_tail_arguments() {
    write_file(FILE_A, b"one\ntwo\n");

    for (tool, line) in [("head", b"one\n"), ("tail", b"two\n")] {
        check(&[tool, "-n", "1", FILE_A], b"", line, 0);

        check_error(&[tool, MISSING], b"", &format!("{tool}: cannot open"), 1);
        check_error(
            &[tool, "-n", "0", MISSING],
            b"",
            &format!("{tool}: cannot open"),
            1,
        );
        check_error(
            &[tool, "-n", "abc"],
            b"",
            &format!("{tool}: invalid count abc"),
            1,
        );
        check_error(&[tool, "-n"], b"", &format!("usage: {tool}"), 1);
        check_error(&[tool, FILE_A, FILE_A], b"", &format!("usage: {tool}"), 1);
    }

    unlink(FILE_A).expect("unlink");
}

fn main(_args: Args) {
    test_head();
    test_tail();
    test_head_tail_arguments();
    test_grep_patterns();
    test_grep_lines();
    test_grep_files();
}

user::entry!(main);
