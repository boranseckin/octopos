#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::{InodeType, Stat};

const USAGE: &str = "usage: cp <source> <target>";

fn stat(path: &str) -> Result<Stat, SysError> {
    File::open(path)?.stat()
}

/// Returns the path to write to:
/// - `target_path` if it is a file,
/// - `target_path/source_file` if it is a directory.
fn resolve_target(source_path: &str, target_path: &str) -> String {
    match stat(target_path) {
        Ok(target) if target.typ == InodeType::DIRECTORY => {
            let name = source_path
                .rsplit('/')
                .next()
                .expect("rsplit yields at least once");
            format!("{target_path}/{name}")
        }

        Ok(_) | Err(SysError::NoEntry) => target_path.to_string(),

        Err(e) => exit_with_msg(format_args!("cp: cannot stat {target_path} ({e})")),
    }
}

/// Returns whether `path` names the open file that `source` describes.
fn is_same_file(source: &Stat, path: &str) -> bool {
    match stat(path) {
        Ok(target) => source.dev == target.dev && source.ino == target.ino,
        Err(SysError::NoEntry) => false,
        Err(e) => exit_with_msg(format_args!("cp: cannot stat {path} ({e})")),
    }
}

fn main(args: Args) {
    if args.len() != 2 {
        exit_with_msg(USAGE);
    }

    let source_path = args.get(0).expect("checked args");
    let mut source = File::open(source_path).or_exit(format_args!("cp: cannot open {source_path}"));
    let stat = source
        .stat()
        .or_exit(format_args!("cp: cannot stat {source_path}"));

    if stat.typ == InodeType::DIRECTORY {
        exit_with_msg("cp: cannot copy a directory");
    }

    let target_path = resolve_target(source_path, args.get(1).expect("checked args"));
    if is_same_file(&stat, &target_path) {
        exit_with_msg("cp: same file");
    }

    let mut target =
        File::create(&target_path).or_exit(format_args!("cp: cannot create {target_path}"));

    let mut chunk = [0u8; 512];
    while let n = source
        .read(&mut chunk)
        .or_exit(format_args!("cp: cannot read from {source_path}"))
        && n > 0
    {
        target
            .write_all(&chunk[..n])
            .or_exit(format_args!("cp: cannot write to {target_path}"));
    }
}

user::entry!(main);
