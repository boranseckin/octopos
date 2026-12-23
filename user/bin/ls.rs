#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::{Directory, InodeType, Stat};

fn type_char(t: InodeType) -> char {
    match t {
        InodeType::FILE => 'f',
        InodeType::DIRECTORY => 'd',
        InodeType::DEVICE => 'D',
        _ => '?',
    }
}

fn print_entry(name: &str, stat: &Stat) {
    println!(
        "{} {:>4} {:>8} {name}",
        type_char(stat.typ),
        stat.ino,
        stat.size,
    );
}

/// Lists `path`. Returns whether every directory entry could be read.
fn ls(path: &str) -> Result<bool, SysError> {
    let mut file = File::open(path)?;
    let stat = file.stat()?;

    if stat.typ != InodeType::DIRECTORY {
        print_entry(path, &stat);
        return Ok(true);
    }

    let mut complete = true;
    let mut buf = [0u8; Directory::SIZE];

    // a directory holds only whole entries, so a short read means the end.
    while file.read(&mut buf)? == buf.len() {
        let dir = Directory::from_bytes(&buf);

        if dir.inum == 0 {
            // empty slot
            continue;
        }

        let name_len = dir
            .name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(dir.name.len());
        let file_name = str::from_utf8(&dir.name[..name_len]).unwrap_or("?");

        let separator = if path.ends_with('/') { "" } else { "/" };
        let file_path = format!("{path}{separator}{file_name}");

        match File::open(&file_path).and_then(|entry| entry.stat()) {
            Ok(stat) => print_entry(file_name, &stat),
            Err(e) => {
                eprintln!("ls: cannot open or stat {file_path} ({e})");
                complete = false;
            }
        }
    }

    Ok(complete)
}

fn main(args: Args) {
    let list = |path| {
        ls(path).unwrap_or_else(|e| {
            eprintln!("ls: cannot list {path} ({e})");
            false
        })
    };

    let success = if args.is_empty() {
        list(".")
    } else {
        args.iter().map(list).fold(true, |all, ok| all & ok)
    };

    if !success {
        exit(1);
    }
}

user::entry!(main);
