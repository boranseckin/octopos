use core::mem;
use core::slice;

use alloc::string::String;
use alloc::vec::Vec;

use crate::abi::OpenFlag;
use crate::exec::exec;
use crate::file::{FILE_TABLE, File, FileType, Whence};
use crate::fs::{Directory, Inode, InodeType, Path};
use crate::log::Operation;
use crate::param::{MAXARG, MAXPATH, NDEV};
use crate::pipe::Pipe;
use crate::proc::current_proc_and_data_mut;
use crate::riscv::PGSIZE;
use crate::sleeplock::SleepLock;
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
            parent.put();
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
    if let Err(e) = Directory::new_empty().write_at(&parent, &mut parent_inner, offset) {
        inode.unlock_put(inode_inner);
        parent.unlock_put(parent_inner);
        err!(e);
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

/// Serializes renames, so that the tree above both parents holds still while their lock order is
/// decided.
static RENAME_LOCK: SleepLock<()> = SleepLock::new((), "rename");

/// Implements [Syscall::Rename](crate::syscall::Syscall::Rename).
pub fn sys_rename(args: &SyscallArgs) -> Result<usize> {
    let old_path = args.fetch_string(args.get_addr(0), MAXPATH)?;
    let new_path = args.fetch_string(args.get_addr(1), MAXPATH)?;

    let _op = Operation::begin();

    let (old_parent, old_name) = Path::new(&old_path).resolve_parent()?;

    let (new_parent, new_name) = match Path::new(&new_path).resolve_parent() {
        Ok(r) => r,
        Err(e) => {
            old_parent.put();
            err!(e);
        }
    };

    // set inside closure, put after on every path
    let mut source = None;
    let mut target = None;

    let result = (|| {
        ensure!(old_parent.dev == new_parent.dev, SysError::CrossDeviceLink);
        ensure!(
            old_name != "." && old_name != ".." && new_name != "." && new_name != "..",
            SysError::InvalidArgument
        );

        // 1. Figure out parent lock ordering
        let _lock = RENAME_LOCK.lock();

        // check if parents are related
        let below_old = Directory::find_branch(&old_parent, &new_parent)?;
        let below_new = Directory::find_branch(&new_parent, &old_parent)?;
        // only one of them can be true (or neither), set the trap to that (or none).
        let trap = below_old.or(below_new);

        let (mut old_inner, mut new_inner);

        if new_parent == old_parent {
            // same parent, no ordering, but must lock it only once.
            old_inner = old_parent.lock();
            new_inner = None;
        } else if below_new.is_some() {
            // new is above old, lock new first
            new_inner = Some(new_parent.lock());
            old_inner = old_parent.lock();
        } else {
            // either old is above new, or they are unrelated, lock old first
            old_inner = old_parent.lock();
            new_inner = Some(new_parent.lock());
        }

        // 2. Check source for errors
        // after locking, check again old parent is still alive
        ensure!(old_inner.nlink != 0, SysError::NoEntry);

        let Some((old_offset, inode)) = Directory::lookup(&old_parent, &mut old_inner, old_name)?
        else {
            err!(SysError::NoEntry);
        };
        let source = source.insert(inode);

        // check if source is the trap (moving a dir into itself, e.g. mv /a /a/b/c)
        ensure!(Some(source.inum) != trap, SysError::InvalidArgument);

        // read the type now so source and target are never locked together
        let source_is_dir = source.lock().typ == InodeType::DIRECTORY;

        // 3. Create the new name
        // the new parent's guard, or the only one if both parents are the same
        let new_locked = new_inner.as_mut().unwrap_or(&mut old_inner);

        // after locking, check again new parent is still alive
        ensure!(new_locked.nlink != 0, SysError::NoEntry);

        match Directory::lookup(&new_parent, new_locked, new_name)? {
            // new name does not exist, create directly
            None => Directory::link(&new_parent, new_locked, new_name, source.inum as u16)?,

            // new name does exist, possibly overwrite
            Some((new_offset, inode)) => {
                let target = target.insert(inode);

                // same inode, return early
                if target == source {
                    return Ok(0);
                }

                // check if target is the trap (target contains source, e.g. mv /a/b/f /a)
                ensure!(Some(target.inum) != trap, SysError::NotEmpty);

                let mut target_inner = target.lock();
                let target_is_dir = target_inner.typ == InodeType::DIRECTORY;

                // if source is dir, target must be a dir
                ensure!(!source_is_dir || target_is_dir, SysError::NotDirectory);

                // if target is dir, source must be a dir
                ensure!(!target_is_dir || source_is_dir, SysError::IsDirectory);

                // if target is dir, it must be empty
                ensure!(
                    !target_is_dir || Directory::is_empty(target, &mut target_inner),
                    SysError::NotEmpty
                );

                // copy source into its new offset
                Directory::new(new_name, source.inum as u16).write_at(
                    &new_parent,
                    new_locked,
                    new_offset,
                )?;

                // target lost its old name in the parent
                // source also lost one, but gained one, no change needed
                target_inner.nlink -= 1;
                target.update(&target_inner);

                if target_is_dir {
                    // removed directory's `..` no longer points to parent, remove one link.
                    new_locked.nlink -= 1;
                    new_parent.update(new_locked);
                }
            }
        }

        // 4. Remove the old name
        Directory::new_empty()
            .write_at(&old_parent, &mut old_inner, old_offset)
            .expect("old entry already exists");

        // 5. Clean up moved directory
        if source_is_dir && let Some(new_inner) = &mut new_inner {
            let mut source_inner = source.lock();

            Directory::new("..", new_parent.inum as u16)
                .write_at(source, &mut source_inner, Directory::SIZE as u32)
                .expect("`..` already exists");

            old_inner.nlink -= 1;
            old_parent.update(&old_inner);

            new_inner.nlink += 1;
            new_parent.update(new_inner);
        }

        Ok(0)
    })();

    [source, target].into_iter().flatten().for_each(Inode::put);
    old_parent.put();
    new_parent.put();

    result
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
