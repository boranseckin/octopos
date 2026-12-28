#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::{mkdir, unlink};
use user::io::{close, pipe};
use user::process::{ExitStatus, KillCause, exec, fork, getpid, kill, wait};

/// Collects a program's stderr. A file rather than a second pipe, so that one reader is enough.
const STDERR_PATH: &str = "/tools_stderr";

const FILE_A: &str = "/tools_a";
const FILE_B: &str = "/tools_b";
const DIR_A: &str = "/tools_dir_a";
const DIR_B: &str = "/tools_dir_b";
const MISSING: &str = "/tools_missing";
const SCRIPT: &str = "/tools_script";

/// Argument that makes this program kill itself, so that `sh` has a command that dies.
const ABORT: &str = "abort";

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

/// Asserts that the file at `path` holds exactly `content`.
fn assert_content(path: &str, content: &[u8]) {
    let file = File::open(path).expect("open file to check");
    assert_eq!(read_all(file), content, "content of {path}");
}

/// Asserts that nothing exists at `path`.
fn assert_missing(path: &str) {
    assert_eq!(
        File::open(path).err(),
        Some(SysError::NoEntry),
        "{path} must not exist"
    );
}

fn test_cp() {
    write_file(FILE_A, b"new");
    mkdir(DIR_A).expect("mkdir");

    // to a new name, then over a longer file
    check(&["cp", FILE_A, FILE_B], b"", b"", 0);
    assert_content(FILE_B, b"new");
    write_file(FILE_B, b"longer than new");
    check(&["cp", FILE_A, FILE_B], b"", b"", 0);
    assert_content(FILE_B, b"new");

    // into a directory, under the name of the source
    let inside = format!("{DIR_A}{FILE_A}");
    for target in [DIR_A, &format!("{DIR_A}/")] {
        check(&["cp", FILE_A, target], b"", b"", 0);
        assert_content(&inside, b"new");
        unlink(&inside).expect("unlink copy");
    }

    // the source would be truncated if it was opened as the target
    check_error(&["cp", FILE_A, FILE_A], b"", "cp: same file", 1);
    check_error(&["cp", FILE_A, "/"], b"", "cp: same file", 1);
    assert_content(FILE_A, b"new");

    check_error(&["cp", MISSING, FILE_B], b"", "cp: cannot open", 1);
    check_error(&["cp", DIR_A, FILE_B], b"", "cp: cannot copy a dir", 1);
    check_error(&["cp", FILE_A], b"", "usage: cp", 1);
    assert_content(FILE_B, b"new");

    unlink(FILE_A).expect("unlink a");
    unlink(FILE_B).expect("unlink b");
    unlink(DIR_A).expect("unlink dir");
}

fn test_mv() {
    write_file(FILE_A, b"moved");
    mkdir(DIR_A).expect("mkdir a");
    mkdir(DIR_B).expect("mkdir b");

    // to a new name, then over an existing file
    check(&["mv", FILE_A, FILE_B], b"", b"", 0);
    assert_missing(FILE_A);
    assert_content(FILE_B, b"moved");
    write_file(FILE_A, b"replaced");
    check(&["mv", FILE_B, FILE_A], b"", b"", 0);
    assert_missing(FILE_B);
    assert_content(FILE_A, b"moved");

    // onto itself, which leaves it alone
    check(&["mv", FILE_A, FILE_A], b"", b"", 0);
    check(&["mv", FILE_A, "/"], b"", b"", 0);
    assert_content(FILE_A, b"moved");

    // into a directory, and back
    let inside = format!("{DIR_A}{FILE_A}");
    for target in [DIR_A, &format!("{DIR_A}/")] {
        check(&["mv", FILE_A, target], b"", b"", 0);
        assert_missing(FILE_A);
        assert_content(&inside, b"moved");
        check(&["mv", &inside, "/"], b"", b"", 0);
        assert_missing(&inside);
        assert_content(FILE_A, b"moved");
    }

    // a directory moves into another one, even if that is empty and could be replaced
    check(&["mv", FILE_A, DIR_A], b"", b"", 0);
    check(&["mv", &format!("{DIR_A}/"), DIR_B], b"", b"", 0);
    assert_missing(DIR_A);
    assert_content(&format!("{DIR_B}{DIR_A}{FILE_A}"), b"moved");
    check(&["mv", &format!("{DIR_B}{DIR_A}"), "/"], b"", b"", 0);
    assert_content(&inside, b"moved");

    // a failure names the path it tried
    let error = format!("mv: cannot move {MISSING} to {DIR_B}{MISSING}");
    check_error(&["mv", MISSING, DIR_B], b"", &error, 1);
    let error = format!("mv: cannot move {DIR_A} to {DIR_A}{DIR_A}");
    check_error(&["mv", DIR_A, DIR_A], b"", &error, 1);
    check_error(&["mv", FILE_A], b"", "usage: mv", 1);

    unlink(&inside).expect("unlink file");
    unlink(DIR_A).expect("unlink a");
    unlink(DIR_B).expect("unlink b");
}

/// Checks a script that prints exactly `stdout` and exits with `code`, both when `sh` reads it from
/// stdin and when it is given as a file.
fn check_script(script: &str, stdout: &str, code: u8) {
    check(&["sh"], script.as_bytes(), stdout.as_bytes(), code);
    write_file(SCRIPT, script.as_bytes());
    check(&["sh", SCRIPT], b"", stdout.as_bytes(), code);
}

/// Checks a script file that prints exactly `stdout` and an error starting with `error`, and exits
/// with `code`.
fn check_script_error(script: &str, stdout: &str, error: &str, code: u8) {
    write_file(SCRIPT, script.as_bytes());
    check_error(&["sh", SCRIPT], stdout.as_bytes(), error, code);
}

fn test_sh_input() {
    check_script("", "", 0);
    check_script("echo one\necho two\n", "one\ntwo\n", 0);
    check_script("echo no newline", "no newline\n", 0);

    // comments start only at the start of a token
    check_script("#!/sh\n\n  # indented\necho a#b # c\n", "a#b\n", 0);

    // commands share the stdin that the script comes from, so sh must not read ahead of them
    check(
        &["sh"],
        b"cat\necho not a command\n",
        b"echo not a command\n",
        0,
    );

    // a script file leaves stdin to its commands
    write_file(SCRIPT, b"cat\necho done\n");
    check(&["sh", SCRIPT], b"typed\n", b"typed\ndone\n", 0);

    write_file(SCRIPT, b"echo \xff\n");
    check_error(&["sh", SCRIPT], b"", "sh: script is not valid UTF-8", 1);
    check_error(&["sh", MISSING], b"", "sh: cannot open /tools_missing", 1);
    check_error(&["sh", SCRIPT, SCRIPT], b"", "usage: sh", 1);

    unlink(SCRIPT).expect("unlink script");
}

fn test_sh_status() {
    write_file(FILE_A, b"text\n");
    let fail = format!("grep missing {FILE_A}\n");

    // the last command decides, and lines without one keep its status
    check_script(&fail, "", 1);
    check_script(&format!("{fail}\n# comment\n"), "", 1);
    check_script(&format!("{fail}echo reset\n"), "reset\n", 0);

    check_script("exit 3\necho unreachable\n", "", 3);
    check_script(&format!("{fail}exit\n"), "", 1);
    check_script(&format!("{fail}exit 0\n"), "", 0);
    check_script_error("exit 256\n", "", "sh: invalid exit code 256", 1);

    // missing, not executable, and killed
    let error = "sh: cannot execute tools_missing";
    check_script_error("tools_missing\n", "", error, 127);
    check_script_error("tools_a\n", "", "sh: cannot execute tools_a", 126);
    let aborted = 128 + KillCause::Abort as u8;
    check_script_error("_tools abort\n", "", "aborted", aborted);

    // a pipeline has the status of its right side, whichever side ends first
    check_script(&format!("grep missing {FILE_A} | cat\n"), "", 0);
    check_script(&format!("echo text | {fail}"), "", 1);
    check_script(&format!("sleep 1 | {fail}"), "", 1);
    check_script_error("_tools abort | cat\n", "", "aborted", 0);
    check_script_error("echo text | _tools abort\n", "", "aborted", aborted);

    // a syntax error ends only its own line
    let error = "sh: syntax error";
    check_script_error(")\n", "", error, 1);
    check_script_error(")\necho after\n", "after\n", error, 0);

    unlink(FILE_A).expect("unlink a");
    unlink(SCRIPT).expect("unlink script");
}

fn test_sh_commands() {
    check_script("echo one; echo two\n", "one\ntwo\n", 0);
    check_script("(echo one; echo two) | grep two\n", "two\n", 0);
    check_script("echo one | cat | cat\n", "one\n", 0);
    check_script("echo background &\n", "background\n", 0);

    let script = format!("echo one > {FILE_A}\necho two >> {FILE_A}\ncat < {FILE_A}\n");
    check_script(&script, "one\ntwo\n", 0);

    // the left side of a pipeline runs once
    write_file(FILE_A, b"");
    check(
        &["sh"],
        format!("echo once >> {FILE_A} | cat\n").as_bytes(),
        b"",
        0,
    );
    assert_content(FILE_A, b"once\n");

    // cd lasts for the rest of the script, and sh also starts outside the root directory
    mkdir(DIR_A).expect("mkdir a");
    write_file(FILE_B, b"cat file\n");
    check_script(
        &format!("cd {DIR_A}\necho inside > file\nsh {FILE_B}\n"),
        "inside\n",
        0,
    );
    let inside = format!("{DIR_A}/file");
    assert_content(&inside, b"inside\n");
    check_script(&format!("grep missing {FILE_A}\ncd /\n"), "", 0);
    let error = "sh: cannot change to directory /tools_missing";
    check_script_error("cd /tools_missing\n", "", error, 1);

    unlink(&inside).expect("unlink inside");
    unlink(DIR_A).expect("unlink directory");
    unlink(FILE_A).expect("unlink a");
    unlink(FILE_B).expect("unlink b");
    unlink(SCRIPT).expect("unlink script");
}

fn main(args: Args) {
    if args.get(0) == Some(ABORT) {
        kill(getpid(), KillCause::Abort).expect("kill this process");
    }

    test_head();
    test_tail();
    test_head_tail_arguments();
    test_grep_patterns();
    test_grep_lines();
    test_grep_files();
    test_cp();
    test_mv();
    test_sh_input();
    test_sh_status();
    test_sh_commands();
}

user::entry!(main);
