#![no_std]
#![no_main]

use core::ptr;

use user::prelude::*;

use user::fs::{Directory, InodeType, MAXPATH};

fn type_char(t: InodeType) -> char {
    match t {
        InodeType::FILE => 'f',
        InodeType::DIRECTORY => 'd',
        InodeType::DEVICE => 'D',
        _ => '?',
    }
}

fn ls(path: &str) {
    let Ok(mut file) = File::open(path) else {
        eprintln!("ls: cannot open {}", path);
        return;
    };

    let Ok(stat) = file.stat() else {
        eprintln!("ls: cannot stat {}", path);
        return;
    };

    match stat.typ {
        InodeType::DIRECTORY => {
            let mut buf = [0u8; size_of::<Directory>()];
            while file.read(&mut buf) == Ok(buf.len()) {
                // SAFETY: buf holds size_of::<Directory>() bytes, and any bytes form a valid
                // Directory since Directory is repr(C) and only has integer fields.
                let dir = unsafe { ptr::read_unaligned(buf.as_ptr().cast::<Directory>()) };

                if dir.inum == 0 {
                    continue; // empty slot
                }

                let mut full_path = [0u8; MAXPATH];

                let mut path_len = path.len();
                let name_len = dir
                    .name
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(dir.name.len());

                full_path[..path_len].copy_from_slice(path.as_bytes());
                if !path.ends_with('/') {
                    full_path[path_len] = b'/';
                    path_len += 1;
                }
                full_path[path_len..path_len + name_len].copy_from_slice(&dir.name[..name_len]);

                let file_name = str::from_utf8(&dir.name[..name_len]).expect("ls: malformed path");
                let file_path =
                    str::from_utf8(&full_path[..path_len + name_len]).expect("ls: malformed path");

                let Ok(file_stat) = File::open(file_path).and_then(|entry| entry.stat()) else {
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

        _ => eprintln!("unknown inode type"),
    }
}

fn main(args: Args) {
    if args.len() < 2 {
        ls(".");
    } else {
        args.args_as_str().for_each(ls);
    }
}

user::entry!(main);
