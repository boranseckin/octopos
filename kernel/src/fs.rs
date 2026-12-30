use core::fmt::Display;
use core::ptr;
use core::slice;

use crate::buf::{BCACHE, Buf};
use crate::error::Traced;
use crate::log::{self, Operation};
use crate::param::{NINODE, ROOTDEV};
use crate::proc::{self, Pod};
use crate::sleeplock::{SleepLock, SleepLockGuard};
use crate::spinlock::SpinLock;
use crate::sync::OnceLock;
use crate::vm::VA;

/// File system magic number
pub const FSMAGIC: u32 = 0x10203042;

/// Root inode number
pub const ROOTINO: u32 = 1;
/// Block size
pub const BSIZE: usize = 1024;
/// Number of direct block addresses in inode
pub const NDIRECT: usize = 12;
/// Number of indirect block addresses in inode
pub const NINDIRECT: usize = BSIZE / size_of::<u32>();
/// Max file size (blocks)
pub const MAXFILE: usize = NDIRECT + NINDIRECT;

/// Inodes per block
pub const IPB: u32 = (BSIZE / size_of::<DiskInode>()) as u32;
/// Bitmap bits per block
pub const BPB: u32 = BSIZE as u32 * 8;
/// Directory entry name size
/// Makes up 64 bytes with the 4-byte `inum` in `Directory`.
pub const DIRSIZE: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsError {
    OutOfBlock,
    OutOfInode,
    OutOfFile,
    OutOfRange,
    OutOfPipe,
    Read,
    Write,
    Resolve,
    Copy,
    Exists,
    NameTooLong,
}

pub type Result<T> = core::result::Result<T, Traced<FsError>>;

impl Display for FsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FsError::OutOfBlock => write!(f, "out of block"),
            FsError::OutOfInode => write!(f, "out of inode"),
            FsError::OutOfRange => write!(f, "out of range"),
            FsError::OutOfFile => write!(f, "out of file"),
            FsError::OutOfPipe => write!(f, "out of pipe"),
            FsError::Read => write!(f, "read error"),
            FsError::Write => write!(f, "write error"),
            FsError::Resolve => write!(f, "resolve error"),
            FsError::Copy => write!(f, "copy error"),
            FsError::Exists => write!(f, "already exists"),
            FsError::NameTooLong => write!(f, "name too long"),
        }
    }
}

pub static SB: OnceLock<SuperBlock> = OnceLock::new();

/// On-disk superblock (read at boot)
#[repr(C)]
#[derive(Debug, Clone)]
pub struct SuperBlock {
    /// Must be `FSMAGIC`
    pub magic: u32,
    /// Size of file system image (blocks)
    pub size: u32,
    /// Number of data blocks
    pub nblocks: u32,
    /// Number of inodes
    pub ninodes: u32,
    /// Number of log blocks
    pub nlogs: u32,
    /// Block number of first log block
    pub logstart: u32,
    /// Block number of first inode block
    pub inodestart: u32,
    /// Block number of first free map block
    pub bmapstart: u32,
}

impl SuperBlock {
    /// Reads the superblock from disk and initializes the global `SB`.
    fn initialize(dev: u32) {
        let buf = BCACHE.read(dev, 1); // superblock is at block 1
        let sb = unsafe { ptr::read_unaligned(buf.data().as_ptr() as *const SuperBlock) };
        BCACHE.release(buf);

        assert_eq!(sb.magic, FSMAGIC, "invalid file system");

        SB.initialize(|| Ok::<_, ()>(sb));
    }
}

/// Initialize the file system.
pub fn init(dev: u32) {
    SuperBlock::initialize(dev);
    log::init(dev, SB.get().unwrap());
    Inode::reclaim(dev);
}

/// A disk block.
/// This is a wrapper around the block number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block(pub u32);

impl Block {
    /// Zeros out the disk block.
    fn zero(&mut self, dev: u32) {
        let mut buf = BCACHE.read(dev, self.0);
        buf.data_mut().fill(0);
        log::write(&buf);
        BCACHE.release(buf);
    }

    /// Allocates a zeroed disk block.
    pub fn alloc(dev: u32) -> Result<Self> {
        let sb = SB.get().unwrap();

        for b in (0..sb.size).step_by(BPB as usize) {
            let mut buf = BCACHE.read(dev, sb.bmapstart + (b / BPB));

            for bi in 0..BPB {
                if b + bi >= sb.size {
                    break;
                }

                let m = 1u8 << (bi % 8);
                if buf.data()[bi as usize / 8] & m == 0 {
                    // block is free, mark it as in use
                    buf.data_mut()[bi as usize / 8] |= m;
                    log::write(&buf);
                    BCACHE.release(buf);

                    let mut block = Self(b + bi);
                    block.zero(dev);

                    return Ok(block);
                }
            }

            BCACHE.release(buf);
        }

        err!(FsError::OutOfBlock)
    }

    /// Frees a disk block.
    pub fn free(self, dev: u32) {
        let sb = SB.get().unwrap();
        let mut buf = BCACHE.read(dev, sb.bmapstart + (self.0 / BPB));
        let bi = self.0 % BPB;
        let m = 1u8 << (bi % 8);

        if buf.data()[bi as usize / 8] & m == 0 {
            panic!("bfree: block already free");
        }

        buf.data_mut()[bi as usize / 8] &= !m;
        log::write(&buf);
        BCACHE.release(buf);
    }
}

/// Inode types
/// This is not an enum because its value comes from disk and from user space so it has to be valid
/// for any bit pattern.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InodeType(u16);

impl InodeType {
    pub const FREE: Self = Self(0);
    pub const DIRECTORY: Self = Self(1);
    pub const FILE: Self = Self(2);
    pub const DEVICE: Self = Self(3);
}

/// On-disk inode structure
#[repr(C)]
#[derive(Debug)]
pub struct DiskInode {
    /// File type
    pub typ: InodeType,
    /// Major device number
    pub major: u16,
    /// Minor device number
    pub minor: u16,
    /// Number of links to inode in file system
    pub nlink: u16,
    // Size of file (bytes)
    pub size: u32,
    // Data block addresses
    pub addrs: [u32; NDIRECT + 1],
}

impl DiskInode {
    /// Returns a mutable reference to the `DiskInode` with number `inum` in the given buffer.
    ///
    /// # Safety
    /// The caller must ensure that `buf` contains the block that holds the inode with number `inum`.
    pub unsafe fn from_buf(buf: &mut Buf, inum: u32) -> &'static mut Self {
        unsafe {
            &mut *(buf
                .data_mut()
                .as_mut_ptr()
                .add((inum % IPB) as usize * size_of::<DiskInode>())
                as *mut DiskInode)
        }
    }
}

/// Inode metadata `fstat` uses to write to user space.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Stat {
    pub size: u64,
    pub dev: u32,
    pub ino: u32,
    pub typ: InodeType,
    pub nlink: u16,
    pub _pad: [u8; 4],
}

const _: () = assert!(size_of::<Stat>() == 24);

// Safety: Stat is repr(C), only has integer fields, and explicit padding.
unsafe impl Pod for Stat {}

/// Cached inode data, protected by sleeplock
#[derive(Debug)]
pub struct InodeInner {
    /// Indicates whether inode has been read from disk
    pub valid: bool,
    pub typ: InodeType,
    pub major: u16,
    pub minor: u16,
    pub nlink: u16,
    pub size: u32,
    pub addrs: [u32; NDIRECT + 1],
}

impl InodeInner {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self {
            valid: false,
            typ: InodeType::FREE,
            major: 0,
            minor: 0,
            nlink: 0,
            size: 0,
            addrs: [0; NDIRECT + 1],
        }
    }
}

/// Metadata about an inode, protected by SpinLock
pub struct InodeMeta {
    /// Device number
    pub dev: u32,
    /// Inode number
    pub inum: u32,
    /// Reference Count
    pub r#ref: u32,
}

impl InodeMeta {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Self {
            dev: 0,
            inum: 0,
            r#ref: 0,
        }
    }
}

/// In-memory inode structure
/// `id` is the index to the actual data in the inode table.
/// Also holds device and inode numbers for quick lookup.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Inode {
    /// Inode table index
    pub id: usize,
    /// Device number
    pub dev: u32,
    /// Inode number
    pub inum: u32,
}

impl Inode {
    pub const fn new(id: usize, dev: u32, inum: u32) -> Self {
        Self { id, dev, inum }
    }
}

pub static INODE_TABLE: InodeTable = InodeTable::new();

pub struct InodeTable {
    meta: SpinLock<[InodeMeta; NINODE]>,
    inner: [SleepLock<InodeInner>; NINODE],
}

impl InodeTable {
    const fn new() -> Self {
        let meta = { SpinLock::new([const { InodeMeta::new() }; NINODE], "itable") };

        let inner = [const { SleepLock::new(InodeInner::new(), "inode") }; NINODE];

        Self { meta, inner }
    }
}

impl Inode {
    /// Allocates an inode on device `dev`.
    /// Marks it allocated by giving it type `type`.
    /// Returns an unlocked but allocated and referenced inode or error.
    pub fn alloc(dev: u32, typ: InodeType) -> Result<Self> {
        let sb = SB.get().unwrap();

        for inum in 1..sb.ninodes {
            let mut buf = BCACHE.read(dev, sb.inodestart + inum / IPB);
            let dinode = unsafe { DiskInode::from_buf(&mut buf, inum) };

            if dinode.typ == InodeType::FREE {
                dinode.typ = typ;
                log::write(&buf);
                BCACHE.release(buf);
                return Self::get(dev, inum);
            }

            BCACHE.release(buf);
        }

        err!(FsError::OutOfInode);
    }

    /// Finds the inode with number `inum` on device `dev` and returns the in-memory copy.
    /// Does not lock the inode and does not read it from disk.
    pub fn get(dev: u32, inum: u32) -> Result<Self> {
        let mut meta = INODE_TABLE.meta.lock();

        let mut empty = None;

        for (id, inode) in meta.iter_mut().enumerate() {
            if inode.r#ref > 0 && inode.dev == dev && inode.inum == inum {
                inode.r#ref += 1;
                return Ok(Self { id, dev, inum });
            }

            if empty.is_none() && inode.r#ref == 0 {
                empty = Some(id);
            }
        }

        if let Some(id) = empty {
            let inode = &mut meta[id];
            inode.dev = dev;
            inode.inum = inum;
            inode.r#ref = 1;

            // # Safety: We have exclusive access to this inode since its ref count is 0.
            let inner = unsafe { INODE_TABLE.inner[id].get_mut_unchecked() };
            inner.valid = false;

            Ok(Self { id, dev, inum })
        } else {
            err!(FsError::OutOfInode)
        }
    }

    /// Copies a modified in-memory inode to disk.
    /// Must be called after every change to an `Inode` field that lives on disk.
    pub fn update(&self, inner: &SleepLockGuard<'_, InodeInner>) {
        let sb = SB.get().unwrap();

        let mut buf = BCACHE.read(self.dev, sb.inodestart + (self.inum / IPB));
        let dinode = unsafe { DiskInode::from_buf(&mut buf, self.inum) };

        dinode.typ = inner.typ;
        dinode.major = inner.major;
        dinode.minor = inner.minor;
        dinode.nlink = inner.nlink;
        dinode.size = inner.size;
        dinode.addrs.copy_from_slice(&inner.addrs);

        log::write(&buf);
        BCACHE.release(buf);
    }

    /// Increments reference count for `inode`.
    /// Returns `Inode` to enable `inode = idup(inode1)` idiom.
    pub fn dup(&self) -> Self {
        let mut meta = INODE_TABLE.meta.lock();
        meta[self.id].r#ref += 1;
        self.clone()
    }

    /// Locks the given `inode`. The lifetime of the lock is static since it comes from the table.
    /// Reads the inode from disk if necessary.
    pub fn lock(&self) -> SleepLockGuard<'static, InodeInner> {
        let sb = SB.get().unwrap();

        let mut inner = INODE_TABLE.inner[self.id].lock();

        if !inner.valid {
            let mut buf = BCACHE.read(self.dev, sb.inodestart + (self.inum / IPB));
            let dinode = unsafe { DiskInode::from_buf(&mut buf, self.inum) };

            inner.typ = dinode.typ;
            inner.major = dinode.major;
            inner.minor = dinode.minor;
            inner.nlink = dinode.nlink;
            inner.size = dinode.size;
            inner.addrs.copy_from_slice(&dinode.addrs);

            BCACHE.release(buf);

            inner.valid = true;
            assert_ne!(inner.typ, InodeType::FREE, "ilock: no type");
        }

        inner
    }

    /// Unlocks the given `inode`.
    pub fn unlock(&self, guard: SleepLockGuard<'static, InodeInner>) {
        drop(guard);
    }

    /// Drops a reference to an in-memory inode.
    /// If that was the last reference, the inode table entry can be recycled.
    /// If that was the last reference and the inode has no links to it, free the inode (and its
    /// content) on disk.
    /// All calls to `iput()` must be inside a transaction in case it has to free the inode.
    pub fn put(mut self) {
        let mut meta = INODE_TABLE.meta.lock();

        if meta[self.id].r#ref == 1 {
            // We are acquiring sleeplock while spinlock is active (interrupts disabled).
            // This is normally problematic since sleeplock can sleep and never wake up but,
            // ref == 1 means no other process can have ip locked, so the inner lock won't block.
            let mut inner = INODE_TABLE.inner[self.id].lock();

            if inner.valid && inner.nlink == 0 {
                // inode has no links and no other refereneces: truncate and free

                drop(meta);

                self.trunc(&mut inner);
                inner.typ = InodeType::FREE;
                self.update(&inner);
                inner.valid = false;

                drop(inner);

                // reacquire meta
                meta = INODE_TABLE.meta.lock();
            }
        }

        meta[self.id].r#ref -= 1;
    }

    /// Common idiom: `unlock()`, then `put()`
    pub fn unlock_put(self, guard: SleepLockGuard<'static, InodeInner>) {
        self.unlock(guard);
        self.put();
    }

    /// Reclaims orphaned inodes on device `dev`.
    /// Called at file system initialization.
    pub fn reclaim(dev: u32) {
        let sb = SB.get().unwrap();

        for inum in 1..sb.ninodes {
            let mut buf = BCACHE.read(dev, sb.inodestart + (inum / IPB));
            let dinode = unsafe { DiskInode::from_buf(&mut buf, inum) };

            let mut inode = None;
            if dinode.typ != InodeType::FREE && dinode.nlink == 0 {
                // this is an orphaned inode
                println!("ireclaim: orphaned inode {}", inum);

                inode.replace(Inode::get(dev, inum));
            }

            BCACHE.release(buf);

            if let Some(Ok(inode)) = inode {
                let _op = Operation::begin();
                let guard = inode.lock();
                inode.unlock(guard);
                inode.put();
            }
        }
    }

    /// Truncates inode (discard contents).
    pub fn trunc(&mut self, inner: &mut SleepLockGuard<'_, InodeInner>) {
        for addr in inner.addrs.iter_mut().take(NDIRECT) {
            if *addr != 0 {
                let block = Block(*addr);
                block.free(self.dev);
                *addr = 0;
            }
        }

        if inner.addrs[NDIRECT] != 0 {
            let buf = BCACHE.read(self.dev, inner.addrs[NDIRECT]);
            let array =
                unsafe { slice::from_raw_parts(buf.data().as_ptr() as *const u32, NINDIRECT) };

            for block in array {
                if *block != 0 {
                    let b = Block(*block);
                    b.free(self.dev);
                }
            }

            BCACHE.release(buf);
            let block = Block(inner.addrs[NDIRECT]);
            block.free(self.dev);
            inner.addrs[NDIRECT] = 0;
        }

        inner.size = 0;
        self.update(inner);
    }

    /// Returns the disk block address of the nth block in `inode`.
    /// If there is no such block, allocates one.
    pub fn map(&self, inner: &mut SleepLockGuard<'_, InodeInner>, block_no: u32) -> Result<u32> {
        let mut block_no = block_no as usize;

        if block_no < NDIRECT {
            let addr = &mut inner.addrs[block_no];

            if *addr == 0 {
                let block = Block::alloc(self.dev)?;
                *addr = block.0;
            }

            return Ok(*addr);
        }

        block_no -= NDIRECT;

        if block_no < NINDIRECT {
            // load indiret block, allocating if necessary
            let in_block_no = &mut inner.addrs[NDIRECT];

            if *in_block_no == 0 {
                let block = Block::alloc(self.dev)?;
                *in_block_no = block.0;
            }

            let mut buf = BCACHE.read(self.dev, *in_block_no);
            let in_block = unsafe {
                slice::from_raw_parts_mut(buf.data_mut().as_mut_ptr() as *mut u32, NINDIRECT)
            };

            let addr = &mut in_block[block_no];
            if *addr == 0 {
                let block = Block::alloc(self.dev)?;

                *addr = block.0;
                log::write(&buf);
            }

            BCACHE.release(buf);

            return Ok(*addr);
        }

        err!(FsError::OutOfRange)
    }

    pub fn stat(&self, inner: &SleepLockGuard<'_, InodeInner>) -> Stat {
        Stat {
            dev: self.dev,
            typ: inner.typ,
            nlink: inner.nlink,
            size: inner.size as u64,
            ino: self.inum,
            ..Default::default()
        }
    }

    /// Reads data from inode.
    /// `dst_user` indicates whether `dst` is a user space address.
    pub fn read(
        &self,
        inner: &mut SleepLockGuard<'_, InodeInner>,
        offset: u32,
        dst: &mut [u8],
        dst_user: bool,
    ) -> Result<u32> {
        let mut dst = dst;
        let mut n = dst.len() as u32;
        let mut offset = offset;

        if offset > inner.size || offset.checked_add(n).is_none() {
            err!(FsError::OutOfRange);
        }

        if offset + n > inner.size {
            n = inner.size - offset;
        }

        let mut total = 0;

        while total < n {
            let addr = match self.map(inner, offset / BSIZE as u32) {
                Ok(addr) => addr,
                Err(e) => err!(e),
            };

            let buf = BCACHE.read(self.dev, addr);

            let m = (n - total).min(BSIZE as u32 - offset % BSIZE as u32);

            let src = &buf.data()[(offset as usize % BSIZE)..][..m as usize];

            if dst_user {
                let dst_va = VA::from(dst.as_mut_ptr() as usize);
                if let Err(e) = proc::copy_to_user(src, dst_va) {
                    BCACHE.release(buf);
                    err!(e.map_kind(|_| FsError::Copy));
                }
            } else {
                unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst.as_mut_ptr(), src.len()) }
            }

            BCACHE.release(buf);

            total += m;
            offset += m;
            dst = &mut dst[m as usize..];
        }

        Ok(total)
    }

    /// Writes data to inode.
    /// `src_user` indicates whether `src` is a user space address.
    pub fn write(
        &self,
        inner: &mut SleepLockGuard<'_, InodeInner>,
        offset: u32,
        src: &[u8],
        src_user: bool,
    ) -> Result<u32> {
        let mut src = src;
        let n = src.len() as u32;
        let mut offset = offset;

        if offset > inner.size || offset.checked_add(n).is_none() {
            err!(FsError::OutOfRange);
        }

        if offset + n > (MAXFILE * BSIZE) as u32 {
            err!(FsError::OutOfRange);
        }

        let mut failed = None;
        let mut total = 0;

        while total < n {
            let addr = match self.map(inner, offset / BSIZE as u32) {
                Ok(a) => a,
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            };

            let mut buf = BCACHE.read(self.dev, addr);
            let m = (n - total).min(BSIZE as u32 - (offset % BSIZE as u32));

            let dst = &mut buf.data_mut()[(offset as usize % BSIZE)..][..m as usize];

            if src_user {
                let src_va = VA::from(src.as_ptr() as usize);
                if let Err(e) = proc::copy_from_user(src_va, dst) {
                    BCACHE.release(buf);
                    failed = Some(e.map_kind(|_| FsError::Copy));
                    break;
                }
            } else {
                unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst.as_mut_ptr(), src.len()) }
            }

            log::write(&buf);
            BCACHE.release(buf);

            total += m;
            offset += m;
            src = &src[m as usize..];
        }

        if offset > inner.size {
            inner.size = offset;
        }

        // write the inode back to disk even if the size didn't change because the loop above might
        // have called `map()` and added a new block to `addrs[]`.
        self.update(inner);

        if let Some(e) = failed {
            err!(e);
        }

        Ok(total)
    }

    pub fn create(
        path: &Path,
        typ: InodeType,
        major: u16,
        minor: u16,
    ) -> Result<(Self, SleepLockGuard<'static, InodeInner>)> {
        let (parent, name) = path.resolve_parent()?;

        let mut parent_inner = parent.lock();

        // check if the file already exists
        let existing = match Directory::lookup(&parent, &mut parent_inner, name) {
            Ok(dir) => dir,
            Err(e) => {
                parent.unlock_put(parent_inner);
                err!(e);
            }
        };

        if let Some((_, inode)) = existing {
            parent.unlock_put(parent_inner);

            let inode_inner = inode.lock();

            // check type matches
            if typ == InodeType::FILE
                && (inode_inner.typ == InodeType::FILE || inode_inner.typ == InodeType::DEVICE)
            {
                return Ok((inode, inode_inner));
            }

            // type mismatch
            inode.unlock_put(inode_inner);
            err!(FsError::Exists);
        }

        let inode = match Self::alloc(parent.dev, typ) {
            Ok(i) => i,
            Err(e) => {
                parent.unlock_put(parent_inner);
                return Err(e);
            }
        };

        let mut inode_inner = inode.lock();
        inode_inner.major = major;
        inode_inner.minor = minor;
        inode_inner.nlink = 1;
        inode.update(&inode_inner);

        let linked = (|| {
            // create `.` and `..` entries if it is a directory
            // no inode.nlink += 1 for `.` to avoid cyclic ref count
            if typ == InodeType::DIRECTORY {
                Directory::link(&inode, &mut inode_inner, ".", inode.inum)?;
                Directory::link(&inode, &mut inode_inner, "..", parent.inum)?;
            }

            // must be last
            Directory::link(&parent, &mut parent_inner, name, inode.inum)
        })();

        // fail
        if let Err(e) = linked {
            inode_inner.nlink = 0;
            inode.update(&inode_inner);
            inode.unlock_put(inode_inner);
            parent.unlock_put(parent_inner);
            err!(e);
        }

        if typ == InodeType::DIRECTORY {
            // success is now guarenteed
            parent_inner.nlink += 1;
            parent.update(&parent_inner);
        }

        parent.unlock_put(parent_inner);

        Ok((inode, inode_inner))
    }
}

#[repr(C)]
#[derive(Debug, Clone)]
pub struct Directory {
    pub inum: u32,
    pub name: [u8; DIRSIZE],
}

const _: () = assert!(BSIZE.is_multiple_of(Directory::SIZE));

impl Directory {
    pub const SIZE: usize = size_of::<Self>();

    pub const fn new_empty() -> Self {
        Self {
            inum: 0,
            name: [0; DIRSIZE],
        }
    }

    /// Creates an entry that names inode `inum`.
    /// `name` must fit in `DIRSIZE`, which is checked by caller (`lookup`).
    pub fn new(name: &str, inum: u32) -> Self {
        debug_assert!(name.len() <= DIRSIZE, "name checked by lookup");

        let mut entry = Self::new_empty();
        entry.inum = inum;
        entry.name[..name.len()].copy_from_slice(name.as_bytes());
        entry
    }

    /// Decodes an entry from its on-disk bytes.
    pub fn from_bytes(bytes: &[u8; Self::SIZE]) -> Self {
        // SAFETY: `bytes` is exactly `SIZE` long, and `Directory` is `repr(C)` with only integer
        // fields and no padding, so any bytes are a valid value.
        unsafe { ptr::read_unaligned(bytes.as_ptr() as *const Self) }
    }

    pub fn as_bytes(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self as *const Self as *const u8, Self::SIZE) }
    }

    fn from_inode(
        inode: &Inode,
        inner: &mut SleepLockGuard<'_, InodeInner>,
        offset: u32,
    ) -> Result<Self> {
        let mut buf = [0; Self::SIZE];
        let read = inode.read(inner, offset, &mut buf, false)?;
        assert_eq!(read as usize, Self::SIZE, "dir read from inode");
        Ok(Self::from_bytes(&buf))
    }

    fn is_name_equal(&self, name: &str) -> bool {
        let end = self.name.iter().position(|&c| c == 0).unwrap_or(DIRSIZE);
        &self.name[..end] == name.as_bytes()
    }

    /// Checks whether the directory is empty (only contains `.` and `..`).
    pub fn is_empty(inode: &Inode, inner: &mut SleepLockGuard<'_, InodeInner>) -> bool {
        for offset in ((2 * Self::SIZE as u32)..inner.size).step_by(Self::SIZE) {
            let dir = Self::from_inode(inode, inner, offset).expect("dir is_empty");
            if dir.inum != 0 {
                return false;
            }
        }

        true
    }

    /// Writes this entry into directory `inode` at byte `offset`.
    /// Overwriting an existing entry needs no new block, but appending one may, and can fail.
    pub fn write_at(
        &self,
        inode: &Inode,
        inner: &mut SleepLockGuard<'_, InodeInner>,
        offset: u32,
    ) -> Result<()> {
        let write = inode.write(inner, offset, self.as_bytes(), false)?;
        debug_assert_eq!(write as usize, Self::SIZE);
        Ok(())
    }

    /// Looks up for a directory entry in a directory.
    /// If found, returns byte offset and Inode.
    pub fn lookup(
        inode: &Inode,
        inner: &mut SleepLockGuard<'_, InodeInner>,
        name: &str,
    ) -> Result<Option<(u32, Inode)>> {
        assert_eq!(inner.typ, InodeType::DIRECTORY, "dirlookup not DIR");

        ensure!(name.len() <= DIRSIZE, FsError::NameTooLong);

        for offset in (0..inner.size).step_by(Self::SIZE) {
            let dir = Self::from_inode(inode, inner, offset)?;

            if dir.inum == 0 {
                continue;
            }

            if dir.is_name_equal(name) {
                // entry matches path element
                let dir_inode = Inode::get(inode.dev, dir.inum)?;
                return Ok(Some((offset, dir_inode)));
            }
        }

        Ok(None)
    }

    /// Writes a new directory entry (name, inum) into the directory Inode.
    pub fn link(
        inode: &Inode,
        inner: &mut SleepLockGuard<'_, InodeInner>,
        name: &str,
        inum: u32,
    ) -> Result<()> {
        // verify directory is alive
        ensure!(inner.nlink != 0, FsError::Resolve);

        // check the name is not present
        if let Some((_, dir)) = Self::lookup(inode, inner, name)? {
            dir.put();
            err!(FsError::Exists);
        }

        let offset = (0..inner.size)
            .step_by(Self::SIZE)
            // find first Some entry (either empty slot or error while reading)
            .find_map(|offset| match Self::from_inode(inode, inner, offset) {
                // check for empty slot (inode == 0)
                Ok(entry) if entry.inum == 0 => Some(Ok(offset)),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            })
            // expose Result inside the Option and return the error
            .transpose()?
            // if still None, use inner.size to append to the end of the directory
            .unwrap_or(inner.size);

        Self::new(name, inum).write_at(inode, inner, offset)
    }

    /// Climbs from directory `start` towards the root, looking for `ancestor`.
    /// Returns the inode number of the child of `ancestor` that the climb came through, or `None`
    /// if `ancestor` is not above `start`.
    ///
    /// The caller must hold the rename lock, so that no directory moves during the climb, and must
    /// not hold any inode lock.
    pub fn find_branch(ancestor: &Inode, start: &Inode) -> Result<Option<u32>> {
        let mut current = start.dup();

        loop {
            let mut inner = current.lock();

            // current dir was removed, error out
            if inner.nlink == 0 {
                current.unlock_put(inner);
                err!(FsError::Resolve)
            }

            // we found root without a match, return none
            if current.inum == ROOTINO {
                current.unlock_put(inner);
                return Ok(None);
            }

            // get the parent of current
            let (_, parent) = match Directory::lookup(&current, &mut inner, "..") {
                Ok(Some(p)) => p,

                Ok(None) => {
                    current.unlock_put(inner);
                    err!(FsError::Resolve);
                }

                Err(e) => {
                    current.unlock_put(inner);
                    err!(e);
                }
            };

            let inum = current.inum;
            current.unlock_put(inner);

            // if parent of current is the ancestor we are looking for, return current
            // e.g. find_branch(/a, /a/b/c)
            // current = b, parent = a, parent is the ancestor, b is the child of the ancestor
            if parent == *ancestor {
                parent.put();

                return Ok(Some(inum));
            }

            // keep moving up the tree
            current = parent;
        }
    }
}

#[derive(Debug, Clone)]
pub struct Path<'a>(&'a str);

impl<'a> Path<'a> {
    pub const fn new(name: &'a str) -> Path<'a> {
        Self(name)
    }

    pub fn as_str(&self) -> &'a str {
        self.0
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn is_absolute(&self) -> bool {
        self.0.starts_with('/')
    }

    /// Returns (next path component, rest).
    /// The returned path has no leading slashes, so the caller can check to see if the component
    /// is the last one (Path == '\0').
    /// If no component to remove, returns None.
    pub fn next_component(&self) -> Option<(&'a str, Path<'a>)> {
        let s = self.0.trim_start_matches('/');

        if s.is_empty() {
            return None;
        }

        match s.find('/') {
            Some(i) => {
                let rest = s[i..].trim_start_matches('/');
                Some((&s[..i], Path(rest)))
            }
            None => Some((s, Path(""))),
        }
    }

    fn resolve_inner(&self, parent: bool) -> Result<(Inode, &'a str)> {
        let mut inode = if self.is_absolute() {
            Inode::get(ROOTDEV, ROOTINO)?
        } else {
            proc::current_proc().data().cwd.dup()
        };

        let mut name = "";
        let mut path = self.clone();

        // walk the path, one component at at time
        while let Some((component, rest)) = path.next_component() {
            let mut inner = inode.lock();

            if inner.typ != InodeType::DIRECTORY {
                inode.unlock_put(inner);
                err!(FsError::Resolve);
            }

            // a removed dir can outlive its parent, leaving `..` pointing at a freed inode.
            // while `nlink > 0`, the parent isn't empty, so it can't be removed.
            if inner.nlink == 0 {
                inode.unlock_put(inner);
                err!(FsError::Resolve);
            }

            // stop one level early
            if parent && rest.is_empty() {
                inode.unlock(inner);
                return Ok((inode, component));
            }

            // get the next inode
            match Directory::lookup(&inode, &mut inner, component) {
                Ok(Some((_, next))) => {
                    inode.unlock_put(inner);
                    inode = next;
                }
                Ok(None) => {
                    inode.unlock_put(inner);
                    err!(FsError::Resolve);
                }
                Err(e) => {
                    inode.unlock_put(inner);
                    return Err(e);
                }
            }

            name = component;
            path = rest;
        }

        // we returned early to put the last inode
        if parent {
            inode.put();
            err!(FsError::Resolve);
        }

        Ok((inode, name))
    }

    /// Resolves the full path to an inode.
    pub fn resolve(&self) -> Result<Inode> {
        self.resolve_inner(false).map(|(inode, _)| inode)
    }

    /// Resolves to the parent directory, returning (parent, final_name).
    pub fn resolve_parent(&self) -> Result<(Inode, &'a str)> {
        self.resolve_inner(true)
    }
}
