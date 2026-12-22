use core::mem;
use core::slice;

use alloc::string::String;
use alloc::vec::Vec;

use crate::abi::OpenFlag;
use crate::exec::exec;
use crate::file::Whence;
use crate::file::{FILE_TABLE, File, FileType};
use crate::fs::{Directory, Inode, InodeType, Path};
use crate::log::Operation;
use crate::param::{MAXARG, MAXPATH, NDEV};
use crate::pipe::Pipe;
use crate::proc::current_proc_and_data_mut;
use crate::riscv::PGSIZE;
use crate::syscall::{Result, SysError, SyscallArgs};
use crate::vm::VA;

/// Allocates a file descriptor for the give file.
/// Takes over file reference from caller on success.
pub fn fd_alloc(file: File) -> Result<usize> {
    let (_proc, data) = current_proc_and_data_mut();

    for (fd, open_file) in data.open_files.iter_mut().enumerate() {
        if open_file.is_none() {
            *open_file = Some(file);
            return Ok(fd);
        }
    }

    err!(SysError::TooManyFiles)
}

/// Implements [Syscall::Dup](crate::syscall::Syscall::Dup).
pub fn sys_dup(args: &SyscallArgs) -> Result<usize> {
    let (_, mut file) = args.get_file(0)?;
    let fd = fd_alloc(file.clone())?;
    file.dup();
    Ok(fd)
}

/// Implements [Syscall::Read](crate::syscall::Syscall::Read).
pub fn sys_read(args: &SyscallArgs) -> Result<usize> {
    let addr = args.get_addr(1);
    let n = args.get_int(2);
    let (_, file) = args.get_file(0)?;
    file.read(addr, n as usize)
}

/// Implements [Syscall::Write](crate::syscall::Syscall::Write).
pub fn sys_write(args: &SyscallArgs) -> Result<usize> {
    let addr = args.get_addr(1);
    let n = args.get_int(2);
    let (_, mut file) = args.get_file(0)?;
    file.write(addr, n as usize)
}

/// Implements [Syscall::Close](crate::syscall::Syscall::Close).
pub fn sys_close(args: &SyscallArgs) -> Result<usize> {
    let (fd, mut file) = args.get_file(0)?;

    let (_proc, data) = current_proc_and_data_mut();

    data.open_files[fd] = None;
    file.close();

    Ok(0)
}

/// Implements [Syscall::Fstat](crate::syscall::Syscall::Fstat).
pub fn sys_fstat(args: &SyscallArgs) -> Result<usize> {
    let addr = args.get_addr(1);
    let (_, file) = args.get_file(0)?;
    file.stat(addr)?;
    Ok(0)
}

/// Implements [Syscall::Link](crate::syscall::Syscall::Link).
pub fn sys_link(args: &SyscallArgs) -> Result<usize> {
    let old = args.fetch_string(args.get_addr(0), MAXPATH)?;
    let new = args.fetch_string(args.get_addr(1), MAXPATH)?;

    let _op = Operation::begin();

    // get the inode of the old
    let old_inode = Path::new(&old).resolve()?;

    let mut old_inner = old_inode.lock();

    // make sure it is not a directory
    if old_inner.typ == InodeType::DIRECTORY {
        old_inode.unlock_put(old_inner);
        err!(SysError::NotPermitted);
    }

    // increment number of links pointing to the inode
    old_inner.nlink += 1;
    old_inode.update(&old_inner);
    old_inode.unlock(old_inner);

    // after incrementing nlink, failures must goto `bad`
    let result = (|| {
        // get the inode of the new's parent
        let (parent, name) = Path::new(&new).resolve_parent()?;

        // make sure they are in the same device
        if parent.dev != old_inode.dev {
            err!(SysError::CrossDeviceLink);
        }

        let mut parent_inner = parent.lock();

        // add the inode to the new's parent
        if let Err(e) = Directory::link(&parent, &mut parent_inner, name, old_inode.inum as u16) {
            parent.unlock_put(parent_inner);
            err!(e);
        }

        parent.unlock_put(parent_inner);
        Ok(0)
    })();

    // bad
    if result.is_err() {
        let mut old_inner = old_inode.lock();
        old_inner.nlink -= 1;
        old_inode.update(&old_inner);
        old_inode.unlock(old_inner);
    }

    old_inode.put();

    result
}

/// Implements [Syscall::Unlink](crate::syscall::Syscall::Unlink).
pub fn sys_unlink(args: &SyscallArgs) -> Result<usize> {
    let path = args.fetch_string(args.get_addr(0), MAXPATH)?;

    let _op = Operation::begin();

    // get the parent inode and name
    let (parent, name) = Path::new(&path).resolve_parent()?;

    let mut parent_inner = parent.lock();

    // cannot unlink `.` or `..`
    if name == "." || name == ".." {
        parent.unlock_put(parent_inner);
        err!(SysError::InvalidArgument);
    }

    // find the inode in the parent's directory entry
    let (offset, inode) = match Directory::lookup(&parent, &mut parent_inner, name) {
        Ok(Some(d)) => d,
        Ok(None) => {
            parent.unlock_put(parent_inner);
            err!(SysError::NoEntry);
        }
        Err(e) => {
            parent.unlock_put(parent_inner);
            err!(e);
        }
    };

    let mut inode_inner = inode.lock();

    assert!(inode_inner.nlink >= 1, "unlink nlink < 1");

    // if the inode is a directory and it is not empty, cannot unlink
    if inode_inner.typ == InodeType::DIRECTORY && !Directory::is_empty(&inode, &mut inode_inner) {
        inode.unlock_put(inode_inner);
        parent.unlock_put(parent_inner);
        err!(SysError::NotEmpty);
    }

    // replace the directory entry with an empty one
    let dir = Directory::new_empty();
    match parent.write(&mut parent_inner, offset, dir.as_bytes(), false) {
        Ok(write) => {
            assert_eq!(write, Directory::SIZE as u32, "unlink write");
        }
        Err(e) => {
            parent.unlock_put(parent_inner);
            err!(e)
        }
    }

    // if it is a directory, decrement parent's link count
    if inode_inner.typ == InodeType::DIRECTORY {
        parent_inner.nlink -= 1;
        parent.update(&parent_inner);
    }
    parent.unlock_put(parent_inner);

    // decrement the inode's link count
    inode_inner.nlink -= 1;
    inode.update(&inode_inner);
    inode.unlock_put(inode_inner);

    Ok(0)
}

/// Implements [Syscall::Open](crate::syscall::Syscall::Open).
pub fn sys_open(args: &SyscallArgs) -> Result<usize> {
    let o_mode = args.get_int(1) as usize;
    ensure!(OpenFlag::is_valid(o_mode), SysError::InvalidArgument);

    let path = args.fetch_string(args.get_addr(0), MAXPATH)?;
    let path = Path::new(&path);

    let _op = Operation::begin();

    let (mut inode, mut inode_inner);

    // either create a new file or find the file from the path
    if (o_mode & OpenFlag::CREATE) != 0 {
        (inode, inode_inner) = Inode::create(&path, InodeType::FILE, 0, 0)?;
    } else {
        inode = path.resolve()?;
        inode_inner = inode.lock();

        // if it is a directory, cannot open with write mode
        if inode_inner.typ == InodeType::DIRECTORY && o_mode != OpenFlag::READ_ONLY {
            inode.unlock_put(inode_inner);
            err!(SysError::IsDirectory);
        }
    }

    // cannot open device out of range
    if inode_inner.typ == InodeType::DEVICE && inode_inner.major >= NDEV as u16 {
        inode.unlock_put(inode_inner);
        err!(SysError::NoEntry);
    }

    // allocate a file structure and a file descriptor
    let (fd, file) = match File::alloc() {
        Ok(mut file) => match fd_alloc(file.clone()) {
            Ok(fd) => (fd, file),
            Err(e) => {
                // if err here, we must also close the file
                file.close();
                inode.unlock_put(inode_inner);
                err!(e);
            }
        },
        Err(e) => {
            inode.unlock_put(inode_inner);
            err!(e);
        }
    };

    let mut file_inner = FILE_TABLE.inner[file.id].lock();

    if inode_inner.typ == InodeType::DEVICE {
        file_inner.r#type = FileType::Device {
            inode: inode.clone(),
            major: inode_inner.major,
        };
    } else {
        file_inner.r#type = FileType::Inode {
            inode: inode.clone(),
        };
        file_inner.offset = 0;
    }

    file_inner.readable = (o_mode & OpenFlag::WRITE_ONLY) == 0;
    file_inner.writeable =
        (o_mode & OpenFlag::WRITE_ONLY) != 0 || (o_mode & OpenFlag::READ_WRITE != 0);
    file_inner.append = (o_mode & OpenFlag::APPEND) != 0;

    if (o_mode & OpenFlag::TRUNCATE) != 0 && inode_inner.typ == InodeType::FILE {
        inode.trunc(&mut inode_inner);
    }

    inode.unlock(inode_inner);

    Ok(fd)
}

/// Implements [Syscall::Mkdir](crate::syscall::Syscall::Mkdir).
pub fn sys_mkdir(args: &SyscallArgs) -> Result<usize> {
    let _op = Operation::begin();

    let path = args.fetch_string(args.get_addr(0), MAXPATH)?;

    let (inode, inode_inner) = Inode::create(&Path::new(&path), InodeType::DIRECTORY, 0, 0)?;

    inode.unlock_put(inode_inner);

    Ok(0)
}

/// Implements [Syscall::Mknod](crate::syscall::Syscall::Mknod).
pub fn sys_mknod(args: &SyscallArgs) -> Result<usize> {
    let _op = Operation::begin();

    let major = args.get_int(1) as u16;
    let minor = args.get_int(2) as u16;
    let path = args.fetch_string(args.get_addr(0), MAXPATH)?;

    let (inode, inner) = Inode::create(&Path::new(&path), InodeType::DEVICE, major, minor)?;

    inode.unlock_put(inner);

    Ok(0)
}

/// Implements [Syscall::Seek](crate::syscall::Syscall::Seek).
pub fn sys_seek(args: &SyscallArgs) -> Result<usize> {
    let (_, mut file) = args.get_file(0)?;
    let offset = args.get_int(1);
    let whence = Whence::try_from(args.get_int(2) as usize)?;
    file.seek(offset, whence)
}

/// Implements [Syscall::Chdir](crate::syscall::Syscall::Chdir).
pub fn sys_chdir(args: &SyscallArgs) -> Result<usize> {
    let (_proc, data) = current_proc_and_data_mut();

    let _op = Operation::begin();

    let path = args.fetch_string(args.get_addr(0), MAXPATH)?;

    let inode = Path::new(&path).resolve()?;
    let inner = inode.lock();

    if inner.typ != InodeType::DIRECTORY {
        inode.unlock_put(inner);
        err!(SysError::NotDirectory);
    }

    inode.unlock(inner);

    let old_cwd = mem::replace(&mut data.cwd, inode);
    old_cwd.put();

    Ok(0)
}

/// Implements [Syscall::Exec](crate::syscall::Syscall::Exec).
pub fn sys_exec(args: &SyscallArgs) -> Result<usize> {
    let uargv = args.get_addr(1);

    let path = args.fetch_string(args.get_addr(0), MAXPATH)?;
    let path = Path::new(&path);

    let (_proc, data) = current_proc_and_data_mut();

    let mut argv_bufs: Vec<String> = Vec::with_capacity(MAXARG);

    for i in 0..MAXARG {
        // fetch pointer argv[i] from user space
        let mut uarg: usize = 0;
        let dst = unsafe {
            slice::from_raw_parts_mut(&mut uarg as *mut usize as *mut u8, size_of::<usize>())
        };
        data.pagetable_mut()
            .copy_from(uargv + i * size_of::<usize>(), dst)?;

        if uarg == 0 {
            break; // NULL terminator
        }

        // fetch string from user space
        let s = args.fetch_string(VA::from(uarg), PGSIZE)?;
        argv_bufs.push(s);
    }

    // if len == MAXARG, no null termination found, too many arguments.
    ensure!(argv_bufs.len() < MAXARG, SysError::InvalidArgument);

    let argv: Vec<&str> = argv_bufs.iter().map(|s| s.as_str()).collect::<Vec<_>>();

    Ok(exec(&path, &argv)?)
}

/// Implements [Syscall::Pipe](crate::syscall::Syscall::Pipe).
pub fn sys_pipe(args: &SyscallArgs) -> Result<usize> {
    // user pointer to array of two integers
    let fd_array = args.get_addr(0);

    let (_proc, data) = current_proc_and_data_mut();

    let (mut read, mut write) = Pipe::alloc()?;

    let fd0 = match fd_alloc(read.clone()) {
        Ok(fd) => fd,
        Err(e) => {
            read.close();
            write.close();
            err!(e);
        }
    };

    let fd1 = match fd_alloc(write.clone()) {
        Ok(fd) => fd,
        Err(e) => {
            data.open_files[fd0] = None;
            read.close();
            write.close();
            err!(e);
        }
    };

    let pagetable = data.pagetable_mut();

    if let Err(e) = pagetable
        .copy_to(&fd0.to_le_bytes(), fd_array)
        .and_then(|_| pagetable.copy_to(&fd1.to_le_bytes(), fd_array + size_of_val(&fd1)))
    {
        data.open_files[fd0] = None;
        data.open_files[fd1] = None;
        read.close();
        write.close();
        err!(e);
    }

    Ok(0)
}

/// Implements [Syscall::Ioctl](crate::syscall::Syscall::Ioctl).
pub fn sys_ioctl(args: &SyscallArgs) -> Result<usize> {
    let ioctl_cmd = args.get_int(1) as usize;
    let ioctl_arg = args.get_int(2) as usize;
    let (_, file) = args.get_file(0)?;
    file.ioctl(ioctl_cmd, ioctl_arg)
}
