use alloc::boxed::Box;

use core::fmt::Display;
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;

use crate::error::{Expected, Traced};
use crate::fs::{FsError, Inode, InodeInner};
use crate::kalloc;
use crate::memlayout::{
    KERNBASE, PCI_ECAM, PCI_MMIO, PHYSTOP, PLIC, QEMU_POWER, RTC, TRAMPOLINE, TRAPFRAME, UART0,
    VIRTIO0,
};
use crate::proc::{self, PROC_TABLE};
use crate::riscv::{
    MAXVA, PGSIZE, PTE_COW, PTE_R, PTE_U, PTE_V, PTE_W, PTE_X, pa_to_pte, pg_round_down,
    pg_round_up, pte_flags, pte_to_pa, px,
    registers::{satp, vma},
};
use crate::sleeplock::SleepLockGuard;
use crate::sync::OnceLock;
use crate::trampoline::trampoline;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmError {
    Alloc,
    InvalidAddress,
    InvalidPage,
    InvalidPte,
    Fs(FsError),
}

pub type Result<T> = core::result::Result<T, Traced<VmError>>;

impl Expected for VmError {}

impl Display for VmError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            VmError::Alloc => write!(f, "allocation error"),
            VmError::InvalidAddress => write!(f, "invalid address"),
            VmError::InvalidPage => write!(f, "invalid page"),
            VmError::InvalidPte => write!(f, "invalid page table entry"),
            VmError::Fs(fs_error) => write!(f, "filesystem error: {fs_error}"),
        }
    }
}

impl From<core::alloc::AllocError> for VmError {
    fn from(_value: core::alloc::AllocError) -> Self {
        Self::Alloc
    }
}

traced_from!(core::alloc::AllocError => VmError);

impl From<FsError> for VmError {
    fn from(value: FsError) -> Self {
        Self::Fs(value)
    }
}

traced_from!(FsError => VmError);

// kernel.ld sets this to end of kernel code
unsafe extern "C" {
    fn etext();
}

macro_rules! impl_ops {
    ($target:ident, $trait:ident, $func:ident, $trait_assign:ident, $func_assign:ident) => {
        impl core::ops::$trait for $target {
            type Output = Self;
            #[inline]
            fn $func(self, rhs: Self) -> Self::Output {
                Self(self.0.$func(rhs.0))
            }
        }

        impl core::ops::$trait<usize> for $target {
            type Output = Self;
            #[inline]
            fn $func(self, rhs: usize) -> Self::Output {
                Self(self.0.$func(rhs))
            }
        }

        impl core::ops::$trait_assign for $target {
            #[inline]
            fn $func_assign(&mut self, rhs: Self) {
                self.0.$func_assign(rhs.0);
            }
        }

        impl core::ops::$trait_assign<usize> for $target {
            #[inline]
            fn $func_assign(&mut self, rhs: usize) {
                self.0.$func_assign(rhs);
            }
        }
    };
}

macro_rules! impl_cmp {
    ($target:ident) => {
        impl core::cmp::PartialEq<usize> for $target {
            fn eq(&self, other: &usize) -> bool {
                self.0.eq(other)
            }
        }

        impl core::cmp::PartialEq<$target> for usize {
            fn eq(&self, other: &$target) -> bool {
                self.eq(&other.0)
            }
        }

        impl core::cmp::PartialOrd<usize> for $target {
            fn partial_cmp(&self, other: &usize) -> core::option::Option<core::cmp::Ordering> {
                self.0.partial_cmp(other)
            }
        }

        impl core::cmp::PartialOrd<$target> for usize {
            fn partial_cmp(&self, other: &$target) -> core::option::Option<core::cmp::Ordering> {
                self.partial_cmp(&other.0)
            }
        }
    };
}

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PA(usize);

impl PA {
    /// Creates a new PA.
    pub const fn new(address: usize) -> Self {
        Self(address)
    }

    /// Returns the underlying usize value of the PA.
    pub fn as_usize(&self) -> usize {
        self.0
    }

    /// Returns the PA as a mutable pointer of type T.
    pub fn as_mut_ptr<T>(&self) -> *mut T {
        self.as_usize() as *mut T
    }

    /// Returns the PA as a PageTableEntry.
    fn as_pte(&self) -> PageTableEntry {
        PageTableEntry::from(*self)
    }
}

impl From<usize> for PA {
    fn from(value: usize) -> Self {
        Self(value)
    }
}

impl_ops!(PA, Add, add, AddAssign, add_assign);
impl_ops!(PA, Sub, sub, SubAssign, sub_assign);
impl_ops!(PA, Rem, rem, RemAssign, rem_assign);
impl_ops!(PA, BitAnd, bitand, BitAndAssign, bitand_assign);
impl_ops!(PA, BitOr, bitor, BitOrAssign, bitor_assign);
impl_ops!(PA, BitXor, bitxor, BitXorAssign, bitxor_assign);
impl_cmp!(PA);

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct VA(usize);

impl VA {
    /// Creates a new VA.
    pub const fn new(address: usize) -> Self {
        Self(address)
    }

    /// Returns the underlying usize value of the VA.
    pub fn as_usize(&self) -> usize {
        self.0
    }

    /// Returns the VA as a mutable pointer of type T.
    pub fn as_mut_ptr<T>(&self) -> *mut T {
        self.as_usize() as *mut T
    }

    pub fn round_down(&self) -> Self {
        Self(pg_round_down(self.as_usize()))
    }

    pub fn round_up(&self) -> Self {
        Self(pg_round_up(self.as_usize()))
    }

    /// Returns the page table index for the given level.
    fn px(&self, level: usize) -> usize {
        px(level, self.as_usize())
    }
}

impl From<usize> for VA {
    fn from(value: usize) -> Self {
        Self(value)
    }
}

impl_ops!(VA, Add, add, AddAssign, add_assign);
impl_ops!(VA, Sub, sub, SubAssign, sub_assign);
impl_ops!(VA, Rem, rem, RemAssign, rem_assign);
impl_ops!(VA, BitAnd, bitand, BitAndAssign, bitand_assign);
impl_ops!(VA, BitOr, bitor, BitOrAssign, bitor_assign);
impl_ops!(VA, BitXor, bitxor, BitXorAssign, bitxor_assign);
impl_cmp!(VA);

#[repr(C, align(4096))]
#[derive(Debug, Clone)]
pub struct Page([u8; PGSIZE]);

impl Page {
    /// Allocates a zeroed, page-aligned physical page and returns its address.
    /// Page is not freed automatically, the caller is responsible.
    pub fn try_new() -> Result<PA> {
        let mem = Box::<Self>::try_new_zeroed()?;
        let mem_ptr = Box::into_raw(unsafe { mem.assume_init() });
        Ok(PA::from(mem_ptr as usize))
    }
}

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct PageTableEntry(usize);

impl PageTableEntry {
    /// Check if the PTE is valid.
    fn is_v(&self) -> bool {
        *self & PTE_V != 0
    }

    /// Check if the PTE is accessible by user mode instructions.
    fn is_u(&self) -> bool {
        *self & PTE_U != 0
    }

    /// Check if the PTE is writable.
    fn is_w(&self) -> bool {
        *self & PTE_W != 0
    }

    fn is_cow(&self) -> bool {
        *self & PTE_COW != 0
    }

    /// Return flags of the PTE (least significant 10 bits).
    fn flags(&self) -> usize {
        pte_flags(self.as_usize())
    }

    /// Check if the PTE is a leaf (pointing to a PA).
    fn is_leaf(&self) -> bool {
        // If the PTE is a leaf, it should have at least one of the permission bits set.
        *self & (PTE_X | PTE_W | PTE_R) != 0
    }

    /// Returns the underlying usize value of the PTE.
    fn as_usize(&self) -> usize {
        self.0
    }

    /// Returns the PA that this PTE points to.
    fn as_pa(&self) -> PA {
        PA::from(pte_to_pa(self.0))
    }
}

impl From<PA> for PageTableEntry {
    fn from(value: PA) -> Self {
        Self(pa_to_pte(value.as_usize()))
    }
}

impl_ops!(PageTableEntry, BitAnd, bitand, BitAndAssign, bitand_assign);
impl_ops!(PageTableEntry, BitOr, bitor, BitOrAssign, bitor_assign);
impl_ops!(PageTableEntry, BitXor, bitxor, BitXorAssign, bitxor_assign);
impl_cmp!(PageTableEntry);

/// Raw Page Table structure, used by `PageTable`.
#[repr(C, align(4096))]
#[derive(Debug, Clone)]
struct RawPageTable([PageTableEntry; 512]);

impl RawPageTable {
    /// Allocates a new zeroed RawPageTable.
    ///
    /// Returns a NonNull pointer to the allocated RawPageTable on success, or Err if allocation fails.
    ///
    /// The caller is responsible for freeing the allocated memory.
    fn try_new() -> Result<NonNull<Self>> {
        let memory: Box<MaybeUninit<RawPageTable>> = Box::try_new_zeroed()?;
        let memory = unsafe { memory.assume_init() };
        Ok(NonNull::new(Box::into_raw(memory)).unwrap())
    }
}

impl core::ops::Deref for RawPageTable {
    type Target = [PageTableEntry; 512];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl core::ops::DerefMut for RawPageTable {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl core::ops::Index<usize> for RawPageTable {
    type Output = PageTableEntry;
    fn index(&self, index: usize) -> &Self::Output {
        &self.0[index]
    }
}

impl core::ops::IndexMut<usize> for RawPageTable {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.0[index]
    }
}

#[derive(Debug, Clone)]
pub struct PageTable {
    ptr: NonNull<RawPageTable>,
}

impl PageTable {
    /// Creates an empty page table.
    ///
    /// Returns a Result containing the new PageTable on success, or Err if allocation fails.
    ///
    /// PageTable is not dropped automatically. Call `free_walk` to free page-table pages.
    pub fn try_new() -> Result<Self> {
        Ok(Self {
            ptr: RawPageTable::try_new()?,
        })
    }

    /// Casts a physical address as a PageTable.
    ///
    /// # Safety: The caller must ensure that `pa` is a valid physical address pointing to a page table.
    unsafe fn from_pa(pa: PA) -> Self {
        Self {
            ptr: NonNull::new(pa.as_mut_ptr()).expect("physical address to be non null"),
        }
    }

    /// Returns the physical address of this page table.
    pub fn as_pa(&self) -> PA {
        PA(self.ptr.as_ptr() as usize)
    }

    /// Returns the address of the PTE in page table that corresponds to virtual address `va`.
    ///
    /// If `alloc` is true, create any required page-table pages.
    /// Otherwise, return an error if any required page-table page doesn't exist.
    ///
    /// Only used by `PageTable::walk()` and `PageTable::walk_mut()`.
    unsafe fn walk_raw(
        mut pagetable: NonNull<RawPageTable>,
        va: VA,
        alloc: bool,
    ) -> Result<*mut PageTableEntry> {
        if va >= MAXVA {
            err!(VmError::InvalidAddress);
        }

        unsafe {
            for level in (1..=2).rev() {
                let pte = pagetable
                    .as_mut()
                    .get_mut(va.px(level))
                    .expect("walk: valid pagetable");

                if pte.is_v() {
                    pagetable = NonNull::new(pte.as_pa().as_mut_ptr()).unwrap();
                } else {
                    if !alloc {
                        err!(VmError::InvalidPage);
                    }

                    pagetable = RawPageTable::try_new()?;
                    *pte = PA::from(pagetable.as_ptr() as usize).as_pte() | PTE_V;
                }
            }

            Ok(pagetable.as_mut().get_mut(va.px(0)).unwrap())
        }
    }

    /// Returns a reference to the PTE in page table that corresponds to virtual address `va`.
    ///
    /// Returns an error if any required page-table page doesn't exist.
    fn walk(&self, va: VA) -> Result<&PageTableEntry> {
        unsafe { Self::walk_raw(self.ptr, va, false).map(|p| &*p) }
    }

    /// Returns a mutable reference to the PTE in page table that corresponds to virtual address
    /// `va`.
    ///
    /// Returns an error if any required page-table page doesn't exist and `alloc` is false.
    /// If `alloc` is true, creates any required page-table pages.
    fn walk_mut(&mut self, va: VA, alloc: bool) -> Result<&mut PageTableEntry> {
        unsafe { Self::walk_raw(self.ptr, va, alloc).map(|p| &mut *p) }
    }

    /// Looks up a virtual address, return the physical address, or Error if not mapped.
    ///
    /// Can only be used to look up user pages.
    fn walk_addr(&self, va: VA) -> Result<PA> {
        if va > MAXVA {
            err!(VmError::InvalidAddress);
        }

        let pte = self.walk(va)?;

        if !pte.is_v() || !pte.is_u() {
            err!(VmError::InvalidPte);
        }

        Ok(pte.as_pa())
    }

    /// Creates PTEs for virtual addresses starting at `va` that refer to physical addresses
    /// starting at `pa`, applying the permissions given in `perm`.
    ///
    /// `va` and `size` must be page-aligned.
    pub fn map_pages(&mut self, va: VA, pa: PA, size: usize, perm: usize) -> Result<()> {
        assert_eq!(va % PGSIZE, 0, "map_pages: va not aligned");
        assert_eq!(size % PGSIZE, 0, "map_pages: size not aligned");
        assert_ne!(size, 0, "map_pages: size");

        let last = va + size - PGSIZE;
        let mut va = va;
        let mut pa = pa;

        loop {
            let pte = self.walk_mut(va, true)?;
            assert!(!pte.is_v(), "map_pages: remap");

            *pte = pa.as_pte() | perm | PTE_V;

            if va == last {
                break;
            }

            va += PGSIZE;
            pa += PGSIZE;
        }

        Ok(())
    }

    /// Recursively frees page-table pages.
    /// All leaf mapping must already have been removed.
    pub fn free_walk(mut self) {
        let pagetable = unsafe { self.ptr.as_mut() };

        // iterate over all 512 PTEs
        for pte in pagetable.iter_mut() {
            if pte.is_v() {
                if pte.is_leaf() {
                    panic!("free_walk: leaf");
                }

                // if this PTE points to a lower-level page tabel
                let child = unsafe { PageTable::from_pa(pte.as_pa()) };
                child.free_walk();
                *pte = PageTableEntry(0);
            }
        }

        // Free pagetable
        let _pt = unsafe { Box::from_raw(self.ptr.as_mut()) };
    }

    pub fn load_elf_segment(
        &self,
        inode: &mut Inode,
        inner: &mut SleepLockGuard<'_, InodeInner>,
        va: VA,
        offset: u32,
        size: usize,
    ) -> Result<()> {
        let mut n: usize;
        for i in (0..size).step_by(PGSIZE) {
            let pa = self.walk_addr(va + i)?;

            if size - i < PGSIZE {
                n = size - i;
            } else {
                n = PGSIZE;
            }

            let dst = unsafe { core::slice::from_raw_parts_mut(pa.as_usize() as *mut u8, n) };
            match inode.read(inner, offset + i as u32, dst, false) {
                Ok(read) if read as usize == dst.len() => {}
                Ok(_) => todo!(),
                Err(e) => err!(e),
            }
        }

        Ok(())
    }
}

/// # Safety
/// `PageTable` exclusively owns its `NonNull<RawPageTable>` heap allocation (analogous to `Box`).
/// It is safe to share `&PageTable` across threads (`Sync`) because mutation requires `&mut self`.
unsafe impl Sync for PageTable {}
/// # Safety
/// `PageTable` exclusively owns its `NonNull<RawPageTable>` heap allocation (analogous to `Box`).
/// It is safe to transfer between threads (`Send`) because the allocation is not aliased.
unsafe impl Send for PageTable {}

pub static KVM: OnceLock<Kvm> = OnceLock::new();

/// Kernel Page Table
#[derive(Debug)]
pub struct Kvm(PageTable);

impl Kvm {
    /// Allocates a new uninitialized kernel page table.
    fn try_new() -> Result<Self> {
        Ok(Self(PageTable::try_new()?))
    }

    /// Maps [va, va+size) to [pa, pa+size) in the kernel page table.
    ///
    /// Only used when booting.
    /// Does not flush TLB or enable paging.
    pub fn map(&mut self, va: VA, pa: PA, size: usize, perm: usize) {
        if let Err(e) = self.0.map_pages(va, pa, size, perm) {
            panic!("kvmmap: {e}");
        }
    }

    /// Sets up the kernel page table by mapping the necessary kernel regions.
    unsafe fn make(&mut self) {
        // uart registers
        self.map(VA::from(UART0), PA::from(UART0), PGSIZE, PTE_R | PTE_W);

        // virtio mmio disk interface
        self.map(VA::from(VIRTIO0), PA::from(VIRTIO0), PGSIZE, PTE_R | PTE_W);

        // pci ecam
        self.map(
            VA::from(PCI_ECAM),
            PA::from(PCI_ECAM),
            // 256 buses * 32 devices * 8 functions * 4KB-page = 0x1000_0000
            256 * 32 * 8 * PGSIZE,
            PTE_R | PTE_W,
        );

        // pci mmio
        self.map(
            VA::from(PCI_MMIO),
            PA::from(PCI_MMIO),
            0x4000_0000,
            PTE_R | PTE_W,
        );

        // qemu test device
        self.map(
            VA::from(QEMU_POWER),
            PA::from(QEMU_POWER),
            PGSIZE,
            PTE_R | PTE_W,
        );

        // RTC
        self.map(VA::from(RTC), PA::from(RTC), PGSIZE, PTE_R);

        // PLIC
        self.map(VA::from(PLIC), PA::from(PLIC), 0x400_0000, PTE_R | PTE_W);

        // kernel text executable and read-only
        self.map(
            VA::from(KERNBASE),
            PA::from(KERNBASE),
            (etext as *const () as usize) - KERNBASE,
            PTE_R | PTE_X,
        );

        // kernel data and the physical RAM
        self.map(
            VA::from(etext as *const () as usize),
            PA::from(etext as *const () as usize),
            PHYSTOP - (etext as *const () as usize),
            PTE_R | PTE_W,
        );

        // trampoline for trap entry/exit mapped to the highest virtual address in the kernel
        self.map(
            VA::from(TRAMPOLINE),
            PA::from(trampoline as *const () as usize),
            PGSIZE,
            PTE_R | PTE_X,
        );

        unsafe { PROC_TABLE.map_stacks(self) };
    }
}

/// User Page Table
#[derive(Debug)]
pub struct Uvm(pub PageTable);

impl Uvm {
    /// Allocates an empty user page table.
    pub fn try_new() -> Result<Self> {
        Ok(Self(PageTable::try_new()?))
    }

    /// Removes `npages` of mappings starting from `va`.
    ///
    /// `va` must be page-aligned.
    /// Pages that were never faulted in (lazy allocation) are silently skipped.
    ///
    /// Optionally, frees the physical memory.
    pub fn unmap(&mut self, va: VA, npages: usize, free: bool) {
        assert!(va.0.is_multiple_of(PGSIZE), "uvmunmap: not aligned");

        for i in (va.0..va.0 + (npages * PGSIZE)).step_by(PGSIZE) {
            match self.0.walk_mut(VA::from(i), false) {
                // An intermediate page-table page is absent; this region was never touched by a
                // page fault.
                Err(_) => continue,

                // Leaf PTE is invalid; page was lazily allocated but never faulted in.
                Ok(pte) if !pte.is_v() => continue,

                // walk always returns the level-0 PTE; a valid non-leaf at level 0 would
                // indicate a page-table corruption.
                Ok(pte) if !pte.is_leaf() => panic!("uvmunmap: not a leaf"),

                // walk returned a valid mapping, proceed to unmap (and optionally free).
                Ok(pte) => {
                    if free {
                        let pa = pte.as_pa();
                        // free page
                        let _pa = unsafe { Box::from_raw(pa.as_mut_ptr::<Page>()) };
                    }
                    *pte = PageTableEntry(0);
                }
            }
        }
    }

    /// Allocates PTEs and physical memory to grow process from `old_size` to `new_size`,
    /// which need not be page aligned.
    ///
    /// Returns the new process size or error.
    pub fn alloc(&mut self, old_size: usize, new_size: usize, xperm: usize) -> Result<usize> {
        if new_size < old_size {
            return Ok(old_size);
        }

        let old_size = pg_round_up(old_size);

        for i in (old_size..new_size).step_by(PGSIZE) {
            let mem = match Page::try_new() {
                Ok(mem) => mem,
                Err(err) => {
                    self.dealloc(i, old_size);
                    err!(err);
                }
            };

            if let Err(err) = self
                .0
                .map_pages(VA::from(i), mem, PGSIZE, PTE_R | PTE_U | xperm)
            {
                let _pg = unsafe { Box::from_raw(mem.as_mut_ptr::<Page>()) };
                self.dealloc(i, old_size);
                err!(err);
            }
        }

        Ok(new_size)
    }

    /// Deallocates user pages to bring the process size from `old_size` to `new_size`.
    ///
    /// `old_size` and `new_size` need not be page-aligned, nor does `new_size` need to be less
    /// than `old_size`. `old_size` can be larger than the actual process size.
    ///
    /// Returns the new process size.
    pub fn dealloc(&mut self, old_size: usize, new_size: usize) -> usize {
        if new_size >= old_size {
            return old_size;
        }

        let original_new_size = new_size;
        let old_size = pg_round_up(old_size);
        let new_size = pg_round_up(new_size);

        if new_size < old_size {
            let npages = (old_size - new_size) / PGSIZE;
            self.unmap(VA::from(new_size), npages, true);
        }

        original_new_size
    }

    /// Frees user memory pages, then frees page-table pages.
    ///
    /// Underlying physical memory is dropped.
    pub fn free(mut self, size: usize) {
        if size > 0 {
            self.unmap(VA::from(0), pg_round_up(size) / PGSIZE, true);
        }
        self.0.free_walk();
    }

    /// Frees a process's page table, and frees the physical memory it refers to.
    ///
    /// Underlying physical memory is dropped.
    pub fn proc_free(mut self, size: usize) {
        self.unmap(VA::from(TRAMPOLINE), 1, false);
        self.unmap(VA::from(TRAPFRAME), 1, false);
        self.free(size);
    }

    /// Copies this prcoess's (parent's) page table and its memory into a child's page table.
    /// Instead of copying the physical memory, we set up copy-on-write (COW) mappings for both
    /// parent and child.
    pub fn copy(&mut self, child: &mut Uvm, size: usize) -> Result<()> {
        for i in (0..size).step_by(PGSIZE) {
            let pte = match self.walk_mut(VA::from(i), false) {
                // intermediate page is absent, lazy allocated
                Err(_) => continue,
                // leaf pte is absent, lazy allocated
                Ok(pte) if !pte.is_v() => continue,

                // allocated pte, map it over
                Ok(pte) => pte,
            };

            // if PTE_W is set, clear it and set COW bit for both parent and child.
            if pte.is_w() {
                *pte &= !PTE_W;
                *pte |= PTE_COW;
            }

            // map child's virtual address to the same physical address as the parent.
            if let Err(err) = child.map_pages(VA::from(i), pte.as_pa(), PGSIZE, pte.flags()) {
                child.unmap(VA::from(0), i / PGSIZE, true);
                err!(err);
            }

            // increment the reference count for the page, it's now shared between parent and child.
            kalloc::increment_ref(pte.as_pa());

            // flush TLB so that the new PTE flags take effect immediately.
            unsafe { vma::sfence() };
        }

        Ok(())
    }

    /// Marks a PTE invalid for user access.
    ///
    /// Used by `exec()` for the user stack guard page.
    pub fn clear(&mut self, va: VA) -> Result<()> {
        let pte = self.walk_mut(va, false)?;
        *pte &= !PTE_U;
        Ok(())
    }

    /// Allocates and maps user memory if process is referencing a page that was lazily allocated
    /// in `sys_sbrk()` or a copy-on-write page.
    ///
    /// Returns the physical address, if successful.
    /// Returns err if `va` is out-of-bounds or write attempt on read-only page.
    ///
    /// # Cases
    /// 1. va is greater than size: out-of-bounds access, page fault
    /// 2. pte is valid and cow is unset: write on read-only page, page fault
    /// 3. pte is valid and cow is set: valid copy-on-write page, copy page as writable
    /// 4. pte is invalid: lazily allocated page, allocate & map new page
    pub fn vmfault(&mut self, va: VA) -> Result<PA> {
        let proc = proc::current_proc();

        if va.as_usize() >= proc.size.load(Ordering::Relaxed) {
            // case 1: out-of-bounds access
            err!(VmError::InvalidAddress);
        }

        let va = va.round_down();

        // ignore error of walk_mut (unmapped pte), case 4 will handle that.
        if let Ok(pte) = self.walk_mut(va, false)
            && pte.is_v()
        {
            if !pte.is_u() || !pte.is_cow() {
                // case 2
                // either a guard page: mapped but not user-accessible
                // or not a cow page: mapped but not writable
                err!(VmError::InvalidAddress);
            }

            // case 3: COW page, copy and remap as writable
            let old_pa = pte.as_pa();
            let new_pa = Page::try_new()?;

            unsafe {
                ptr::copy_nonoverlapping(
                    old_pa.as_mut_ptr::<u8>(),
                    new_pa.as_mut_ptr::<u8>(),
                    PGSIZE,
                );
            }

            // install new page with write enabled and COW disabled
            let flags = (pte.flags() & !PTE_COW) | PTE_W;
            *pte = new_pa.as_pte() | flags;

            // drop our reference to the original page.
            // this page will be truly deallocated by `kalloc` when all refs are dropped.
            // # Safety: old_pa was allocated by parent process and is a valid pointer to a Page.
            drop(unsafe { Box::from_raw(old_pa.as_mut_ptr::<Page>()) });

            return Ok(new_pa);
        }

        // case 4: pte absent, lazily allocate a new page
        let pa = Page::try_new()?;
        if let Err(e) = self.map_pages(va, pa, PGSIZE, PTE_W | PTE_U | PTE_R) {
            // # Safety: mem_ptr was allocated above and is not mapped in pagetable.
            drop(unsafe { Box::from_raw(pa.as_mut_ptr::<Page>()) });
            err!(e);
        }

        Ok(pa)
    }

    /// Copies bytes from `src` to `dst` virtual address in the current pagetable.
    pub fn copy_to(&mut self, src: &[u8], dst: VA) -> Result<()> {
        let mut src = src;
        let mut dstva = dst.as_usize();

        while !src.is_empty() {
            let va0 = pg_round_down(dstva);

            if va0 > MAXVA {
                err!(VmError::InvalidAddress);
            }

            let pa0 = match self.walk(VA::from(va0)) {
                Ok(pte) if pte.is_v() && pte.is_u() && pte.is_w() => pte.as_pa(),
                _ => self.vmfault(VA::from(va0))?,
            };

            let pte = self.walk(VA::from(va0))?;

            // forbid copy_out over read-only user text pages
            if !pte.is_w() {
                err!(VmError::InvalidPte);
            }

            let n = (PGSIZE - (dstva - va0)).min(src.len());

            unsafe {
                let src_ptr = src[..n].as_ptr();
                let dst_ptr = (pa0.as_usize() + (dstva - va0)) as *mut u8;
                ptr::copy_nonoverlapping(src_ptr, dst_ptr, n);
            }

            src = &src[n..];
            dstva = va0 + PGSIZE;
        }

        Ok(())
    }

    /// Copy bytes from `src` virtual address in the current pagetable to `dst`.
    pub fn copy_from(&mut self, src: VA, dst: &mut [u8]) -> Result<()> {
        let mut srcva = src.as_usize();
        let mut dst = dst;

        while !dst.is_empty() {
            let va0 = pg_round_down(srcva);
            let pa0 = match self.walk_addr(VA::from(va0)) {
                Ok(pa0) => pa0,
                Err(_) => self.vmfault(VA::from(va0))?,
            };

            let n = (PGSIZE - (srcva - va0)).min(dst.len());

            unsafe {
                let src_ptr = (pa0.0 + (srcva - va0)) as *const u8;
                let dst_ptr = dst.as_mut_ptr();
                ptr::copy_nonoverlapping(src_ptr, dst_ptr, n);
            }

            dst = &mut dst[n..];
            srcva = va0 + PGSIZE;
        }

        Ok(())
    }
}

impl core::ops::Deref for Uvm {
    type Target = PageTable;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl core::ops::DerefMut for Uvm {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Initializes the kernel page table.
///
/// Since KVM is static, the non-const initialization is done here.
///
/// # Safety
/// Must be called only once during kernel initialization.
pub unsafe fn init() {
    unsafe {
        KVM.initialize(|| {
            let mut kvm = Kvm::try_new()?;
            kvm.make();
            Ok::<_, Traced<VmError>>(kvm)
        });
    }

    println!("kvm  init");
}

/// Switches hardware page table register to the kernel's page table and enables paging.
///
/// # Safety
/// Must be called only once per hart during kernel initialization.
pub unsafe fn init_hart() {
    unsafe {
        // wait for any previous writes to the page table memory to finish
        vma::sfence();

        // set kvm as the page table address
        satp::write(satp::make(KVM.get().unwrap().0.as_pa().as_usize()));

        // flush stale entries from the TLB
        vma::sfence();
    }
}
