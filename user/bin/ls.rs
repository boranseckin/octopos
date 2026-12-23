#![no_std]
#![no_main]

use user::prelude::*;

use user::fs::{Directory, InodeType};

fn type_char(t: InodeType) -> char {
    match t {
        InodeType::FILE => 'f',
        InodeType::DIRECTORY => 'd',
        InodeType::DEVICE => 'D',
        _ => '?',
    }
}

fn ls(path: &str) -> bool {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("ls: cannot open {path} ({e})");
            return false;
        }
    };

    let stat = match file.stat() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ls: cannot stat {path} ({e})");
            return false;
        }
    };

    match stat.typ {
        InodeType::DIRECTORY => {
            let mut buf = [0u8; Directory::SIZE];
            loop {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(len) if len != buf.len() => {
                        eprintln!("ls: cannot read directory {path} (length mismatch {len})");
                        return false;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        eprintln!("ls: cannot read directory entry {path} ({e})");
                        return false;
                    }
                }

                let dir = Directory::from_bytes(&buf);

                if dir.inum == 0 {
                    continue; // empty slot
                }

                let name_len = dir
                    .name
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(dir.name.len());
                let file_name = str::from_utf8(&dir.name[..name_len]).unwrap_or("?");

                let separator = if path.ends_with('/') { "" } else { "/" };
                let file_path = format!("{path}{separator}{file_name}");

                let Ok(file_stat) = File::open(&file_path).and_then(|entry| entry.stat()) else {
                    eprintln!("ls: cannot open or stat {}", file_name);
                    continue;
                };

                println!(
                    "{} {:>4} {:>8} {}",
                    type_char(file_stat.typ),
                    file_stat.ino,
                    file_stat.size,
                    file_name,
                );
            }
        }

        InodeType::FILE | InodeType::DEVICE => {
            println!(
                "{} {:>4} {:>8} {}",
                type_char(stat.typ),
                stat.ino,
                stat.size,
                path
            );
        }

        InodeType::FREE => {}

        _ => {
            eprintln!("ls: unknown inode type");
            return false;
        }
    }

    true
}

fn main(args: Args) {
    let result = if args.is_empty() {
        ls(".")
    } else {
        args.iter().map(ls).fold(true, |acc, r| acc & r)
    };

    if !result {
        exit(1);
    }
}

user::entry!(main);
