#![no_std]
#![no_main]

use core::iter::Peekable;
use core::str::Chars;

use user::prelude::*;

use user::fs::{MAXPATH, chdir};
use user::io::{BufReader, Ioctl, LineEditor, Stdin, close, ioctl, pipe};
use user::process::{ExitStatus, KillCause, exec, fork, wait};

const USAGE: &str = "usage: sh [<file>]";

const MAXARGS: usize = 16;
const MAXNODES: usize = 16;
const MAXDEPTH: usize = 16;
const MAXARGV: usize = 32;

#[derive(Debug, Clone, Copy)]
enum CommandType<'a> {
    /// A single command with arguments, e.g. `ls -l`
    Exec { argv_start: usize, argc: usize },

    /// A command with output redirection, e.g. `ls > out.txt`
    Redirect {
        cmd: usize,
        file: &'a str,
        mode: usize,
        fd: Fd,
    },

    /// Two commands connected by a pipe, e.g. `ls | grep foo`
    Pipe { left: usize, right: usize },

    /// Two commands separated by `;`, e.g. `ls; echo done`
    List { left: usize, right: usize },

    /// A command followed by `&`, e.g. `sleep 10 &`
    Background { cmd: usize },
}

#[derive(Debug)]
struct Arena<'a> {
    nodes: [Option<CommandType<'a>>; MAXNODES],
    node_count: usize,
    argv: [&'a str; MAXARGV],
    argv_count: usize,
}

impl<'a> Arena<'a> {
    fn node(&self, index: usize) -> CommandType<'a> {
        self.nodes[index].expect("parser only links indices it allocated")
    }

    fn push_arg(&mut self, arg: &'a str) {
        if self.argv_count >= self.argv.len() {
            exit_with_msg("sh: line too complex");
        }

        self.argv[self.argv_count] = arg;
        self.argv_count += 1;
    }
}

#[derive(Debug)]
struct Tokenizer<'a> {
    input: &'a str,
    iter: Peekable<Chars<'a>>,
    cursor: usize,
}

impl<'a> Tokenizer<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            iter: input.chars().peekable(),
            cursor: 0,
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.iter.peek().copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.iter.next()?;
        self.cursor += c.len_utf8();
        Some(c)
    }

    fn next_token(&mut self) -> Option<&'a str> {
        while let Some(c) = self.peek()
            && c.is_whitespace()
        {
            self.next();
        }

        let start = self.cursor;

        if let Some(c) = self.next() {
            match c {
                // comments
                '#' => None,

                // single-char tokens
                '|' | '(' | ')' | ';' | '&' | '<' => Some(&self.input[start..self.cursor]),

                // double-char token ">>"
                '>' => {
                    if self.peek() == Some('>') {
                        self.next();
                    }
                    Some(&self.input[start..self.cursor])
                }

                // word token
                _ => {
                    // read until next whitespace or special char
                    while let Some(c) = self.peek() {
                        if c.is_whitespace() || "|();&<>".contains(c) {
                            break;
                        }

                        self.next();
                    }

                    Some(&self.input[start..self.cursor])
                }
            }
        } else {
            None
        }
    }
}

impl<'a> Iterator for Tokenizer<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_token()
    }
}

/// line     = pipe ( '&' )* ( ';' line )?
/// pipe     = exec ( '|' pipe )?
/// exec     = ( '(' line ')' | arg* ) redirs
/// redirs   = ( '<' | '>' | '>>' ) filename )*
#[derive(Debug)]
struct Parser<'a> {
    tokens: Peekable<Tokenizer<'a>>,
    arena: Arena<'a>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            tokens: Tokenizer::new(input).peekable(),
            arena: Arena {
                nodes: [const { None }; MAXNODES],
                node_count: 0,
                argv: [""; MAXARGV],
                argv_count: 0,
            },
        }
    }

    fn alloc_cmd(&mut self, cmd: CommandType<'a>) -> usize {
        if self.arena.node_count >= self.arena.nodes.len() {
            exit_with_msg("sh: line too complex");
        }

        let idx = self.arena.node_count;
        self.arena.nodes[idx] = Some(cmd);
        self.arena.node_count += 1;

        idx
    }

    fn peek_token(&mut self) -> Option<&'a str> {
        self.tokens.peek().copied()
    }

    fn next_token(&mut self) -> Option<&'a str> {
        self.tokens.next()
    }

    fn parse_line(&mut self, depth: usize) -> Option<CommandType<'a>> {
        if depth > MAXDEPTH {
            exit_with_msg("sh: nested too deeply");
        }

        let mut cmd = self.parse_pipe(depth + 1)?;

        if self.peek_token() == Some("&") {
            self.next_token();
            cmd = CommandType::Background {
                cmd: self.alloc_cmd(cmd),
            };
        }

        if self.peek_token() == Some(";") {
            self.next_token();
            if let Some(right) = self.parse_line(depth + 1) {
                return Some(CommandType::List {
                    left: self.alloc_cmd(cmd),
                    right: self.alloc_cmd(right),
                });
            };
        }

        Some(cmd)
    }

    fn parse_pipe(&mut self, depth: usize) -> Option<CommandType<'a>> {
        if depth > MAXDEPTH {
            exit_with_msg("sh: nested too deeply");
        }

        let left = self.parse_exec(depth + 1)?;

        if self.peek_token() == Some("|") {
            self.next_token();
            let right = self.parse_pipe(depth + 1)?;
            return Some(CommandType::Pipe {
                left: self.alloc_cmd(left),
                right: self.alloc_cmd(right),
            });
        }

        Some(left)
    }

    fn parse_exec(&mut self, depth: usize) -> Option<CommandType<'a>> {
        if depth > MAXDEPTH {
            exit_with_msg("sh: nested too deeply");
        }

        // handle sub-shell
        if self.peek_token() == Some("(") {
            self.next_token();
            let cmd = self.parse_line(depth + 1)?;
            if self.peek_token() != Some(")") {
                exit_with_msg("sh: syntax error (expected ')')");
            }
            self.next_token();
            return Some(self.parse_redirects(cmd));
        }

        let argv_start = self.arena.argv_count;
        let mut argc = 0;

        while let Some(token) = self.peek_token() {
            if "|()&;<>>".contains(token) {
                break;
            }

            if argc >= MAXARGS {
                exit_with_msg("sh: too many arguments")
            }

            self.arena.push_arg(token);
            argc += 1;
            self.next_token();
        }

        if argc == 0 {
            return None;
        }

        let cmd = CommandType::Exec { argv_start, argc };

        Some(self.parse_redirects(cmd))
    }

    fn parse_redirects(&mut self, mut cmd: CommandType<'a>) -> CommandType<'a> {
        while let Some(token) = self.peek_token() {
            match token {
                "<" => {
                    self.next_token();
                    let file = self
                        .next_token()
                        .or_exit("sh: syntax error (missing file after '<')");
                    let inner = self.alloc_cmd(cmd);
                    cmd = CommandType::Redirect {
                        cmd: inner,
                        file,
                        mode: OpenFlag::READ_ONLY,
                        fd: Fd::STDIN,
                    };
                }
                ">" => {
                    self.next_token();
                    let file = self
                        .next_token()
                        .or_exit("sh: syntax error (missing file after '>')");
                    let inner = self.alloc_cmd(cmd);
                    cmd = CommandType::Redirect {
                        cmd: inner,
                        file,
                        mode: OpenFlag::WRITE_ONLY | OpenFlag::CREATE | OpenFlag::TRUNCATE,
                        fd: Fd::STDOUT,
                    };
                }
                ">>" => {
                    self.next_token();
                    let file = self
                        .next_token()
                        .or_exit("sh: syntax error (missing file after '>>')");
                    let inner = self.alloc_cmd(cmd);
                    cmd = CommandType::Redirect {
                        cmd: inner,
                        file,
                        mode: OpenFlag::WRITE_ONLY | OpenFlag::CREATE | OpenFlag::APPEND,
                        fd: Fd::STDOUT,
                    };
                }
                _ => break,
            }
        }

        cmd
    }

    fn parse(&mut self) -> Option<CommandType<'a>> {
        let line = self.parse_line(0);
        if let Some(t) = self.peek_token() {
            exit_with_msg(format_args!("sh: syntax error (unexpected '{t}')"));
        }
        line
    }
}

impl<'a> Iterator for Parser<'a> {
    type Item = CommandType<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.parse()
    }
}

fn run_cmd(cmd: CommandType, arena: &Arena) -> ! {
    let mut cmd = cmd;
    loop {
        cmd = match cmd {
            CommandType::Exec { argv_start, argc } => {
                exec_cmd(
                    arena.argv[argv_start],
                    &arena.argv[argv_start..argv_start + argc],
                );
            }

            CommandType::Redirect {
                cmd,
                file,
                mode,
                fd,
            } => {
                close(fd).expect("redirected fd is stdin or stdout, which are open");
                let opened =
                    File::open_with(file, mode).or_exit(format_args!("sh: cannot open {file}"));

                // The file took the lowest free fd, so now fd 0 or 1 points to it.
                // Release ownership so that it stays open across exec.
                opened.into_fd();
                arena.node(cmd)
            }

            CommandType::Pipe { left, right } => {
                let (read_file, write_file) = pipe().or_exit("sh: cannot create pipe");

                // exec does not run destructors, so each child drops the pipe ends it does not use
                // explicitly. A write end left open would keep the reader from ever seeing EOF.
                if fork().or_exit("sh: cannot fork") == 0 {
                    // won't read from pipe, close read side
                    drop(read_file);
                    // close STDOUT to free fd 1
                    close(Fd::STDOUT).expect("stdout to be open");
                    // dup the write end into the lowest free fd (1)
                    // into_fd keeps it open after the clone
                    write_file
                        .try_clone()
                        .or_exit("sh: cannot duplicate write end")
                        .into_fd();
                    // won't need the original fd anymore
                    drop(write_file);

                    // exec writes to STDOUT will go to fd 1, which is now the pipe
                    arena.node(left)
                } else {
                    let right_child = fork().or_exit("sh: cannot fork");
                    if right_child == 0 {
                        // won't write to pipe, close write side
                        drop(write_file);
                        // close STDIN to free fd 0
                        close(Fd::STDIN).expect("stdin to be open");
                        // dup the read end into the lowest free fd (0)
                        // into_fd keeps it open after the clone
                        read_file
                            .try_clone()
                            .or_exit("sh: cannot duplicate read end")
                            .into_fd();
                        // won't need the original fd anymore
                        drop(read_file);

                        // exec reads from STDIN will come from fd 0, which is now the pipe
                        arena.node(right)
                    } else {
                        // parent closes pipes before waiting, or the right side would never see EOF
                        drop(read_file);
                        drop(write_file);

                        // exit status of pipeline should be the right side's
                        // but either side can finish first, so check pids
                        let mut code = 0;
                        for _ in 0..2 {
                            let (pid, status) = wait().or_exit("sh: cannot wait");
                            let child_code = report(status);
                            if pid == right_child {
                                code = child_code;
                            }
                        }

                        exit(code);
                    }
                }
            }

            CommandType::List { left, right } => {
                let pid = fork().or_exit("sh: cannot fork");

                if pid == 0 {
                    arena.node(left)
                } else {
                    let (_, status) = wait().or_exit("sh: cannot wait");
                    report(status);
                    arena.node(right)
                }
            }

            CommandType::Background { cmd } => {
                let pid = fork().or_exit("sh: cannot fork");

                if pid == 0 {
                    arena.node(cmd)
                } else {
                    // do not wait
                    // background jobs are reaped by init.
                    // no error reporting with wait status.
                    exit(0);
                }
            }
        }
    }
}

/// Executes a commands.
/// Exits with code `127` if command was not found or `126` if command failed to execute.
fn exec_cmd(cmd: &str, args: &[&str]) -> ! {
    if cmd.len() >= MAXPATH {
        exit_with_msg("sh: command too long");
    }

    // Build path: "/cmd"
    let mut path_buf = [0u8; MAXPATH];
    path_buf[0] = b'/';
    path_buf[1..1 + cmd.len()].copy_from_slice(cmd.as_bytes());
    let path_str = unsafe { core::str::from_utf8_unchecked(&path_buf[..1 + cmd.len()]) };

    let err = exec(path_str, args);
    eprintln!("sh: cannot execute {cmd} ({err})");
    exit(if err == SysError::NoEntry { 127 } else { 126 });
}

/// Returns a numerical exit status code and prints the cause if the process was killed.
/// `Interrupt` and `BrokenPipe` are ignored.
fn report(status: ExitStatus) -> u8 {
    match status {
        ExitStatus::Exited(code) => code,
        ExitStatus::Killed(cause) => {
            match cause {
                KillCause::Interrupt | KillCause::BrokenPipe => {}
                _ => eprintln!("{cause}"),
            }
            128 + cause as u8
        }
    }
}

/// Parses `line` and dispatches the command.
/// `exit` and `cd` are handled from the parent, other commands fork before executing.
/// `last` holds the value of the last executed line's status code.
/// `interactive` dictates if console's foreground pid is set or not (for ctrl-C).
fn handle_line(line: &str, last: u8, interactive: bool) -> u8 {
    let mut tokenizer = Tokenizer::new(line);

    match tokenizer.next_token() {
        Some("exit") => {
            let code = tokenizer.next_token().map_or(last, |arg| {
                arg.parse()
                    .ok()
                    .or_exit(format_args!("sh: invalid exit code {arg}"))
            });
            exit(code);
        }

        Some("cd") => {
            // chdir must happen from the parent, do not fork
            let path = tokenizer.next_token().unwrap_or("/");

            if let Err(e) = chdir(path) {
                eprintln!("sh: cannot change to directory {} ({})", path, e);
                return 1;
            }

            0
        }

        Some(_) => {
            // Fork first, then parse & execute in child
            let pid = match fork() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("sh: cannot fork ({e})");
                    return 1;
                }
            };

            if pid == 0 {
                let mut parser = Parser::new(line);
                let root = parser.parse().or_exit("sh: syntax error");
                run_cmd(root, &parser.arena);
            } else {
                if interactive {
                    ioctl(Fd::STDIN, Ioctl::CONSOLE_SET_FG_PID, pid)
                        .or_exit("sh: cannot set console pid");
                }

                let (_, status) = wait().or_exit("sh: cannot wait");
                let code = report(status);

                if interactive {
                    ioctl(Fd::STDIN, Ioctl::CONSOLE_SET_FG_PID, 0)
                        .or_exit("sh: cannot unset console pid");
                }

                code
            }
        }

        None => last,
    }
}

/// Executes the script line by line from the reader.
/// Exits with error if the script includes non-UTF-8 characters.
fn run_script(mut reader: BufReader<impl Read>) -> u8 {
    let mut status = 0;
    let mut buf = vec![];

    while reader
        .read_until(b'\n', &mut buf)
        .or_exit("sh: cannot read script")
        > 0
    {
        let line = str::from_utf8(&buf).or_exit("sh: script is not valid UTF-8");
        status = handle_line(line, status, false);
        buf.clear();
    }

    status
}

fn main(args: Args) {
    if args.len() > 1 {
        exit_with_msg(USAGE);
    }

    // ensure that three file descriptors are open
    loop {
        let console =
            File::open_with("/console", OpenFlag::READ_WRITE).or_exit("sh: cannot open console");

        // All three are open once the console lands above them; drop closes that extra one.
        if console.as_fd().as_raw() >= 3 {
            break;
        }

        // It filled a missing fd 0, 1 or 2, so keep it there.
        console.into_fd();
    }

    let exit_code = if let Some(path) = args.get(0) {
        let file = File::open(path).or_exit(format_args!("sh: cannot open {path}"));
        run_script(BufReader::new(file))
    } else if ioctl(Fd::STDIN, Ioctl::CONSOLE_SET_RAW, 0).is_ok() {
        // test stdin is the console and not a redirected stream.
        // setting raw to 0 is harmless, and will be overwritten by `read_line` shortly.
        let mut editor = LineEditor::with_history("/etc/sh_history");
        let mut exit_code = 0;
        while let Some(line) = editor.read_line("$ ") {
            exit_code = handle_line(line, exit_code, true);
        }
        exit_code
    } else {
        // not a console, so this must be a redirected stream (fd 0).
        // children share stdin (fd 0), so never read past the current line.
        run_script(BufReader::with_capacity(1, Stdin))
    };

    exit(exit_code);
}

user::entry!(main);
