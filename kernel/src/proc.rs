use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use alloc::boxed::Box;
use alloc::slice;

use crate::error::Traced;
use crate::exec::exec;
use crate::file::File;
use crate::fs::{self, Inode, Path};
use crate::log::Operation;
use crate::memlayout::{TRAMPOLINE, TRAPFRAME};
use crate::param::{MAX_PROC_NAME, NCPU, NKSTACK_PAGES, NOFILE, NPROC, ROOTDEV};
use crate::riscv::{PGSIZE, PTE_R, PTE_W, PTE_X, interrupts, registers::tp};
use crate::spinlock::{SpinLock, SpinLockGuard};
use crate::stack::{BootStack, KernelStack};
use crate::swtch::swtch;
use crate::sync::OnceLock;
use crate::syscall::SysError;
use crate::trampoline::trampoline;
use crate::trap::usertrapret;
use crate::vm::{self, Kvm, PA, Page, Uvm, VA, VmError};

pub static CPU_TABLE: CpuTable = CpuTable::new();
pub static PROC_TABLE: ProcTable = ProcTable::new();
pub static INIT_PROC: OnceLock<&Proc> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcError {
    OutOfProc,
    InvalidSize,
    Vm(VmError),
    Sys(SysError),
}

pub type Result<T> = core::result::Result<T, Traced<ProcError>>;

impl From<VmError> for ProcError {
    fn from(value: VmError) -> Self {
        Self::Vm(value)
    }
}

traced_from!(VmError => ProcError);

impl From<SysError> for ProcError {
    fn from(value: SysError) -> Self {
        Self::Sys(value)
    }
}

traced_from!(SysError => ProcError);

impl From<core::alloc::AllocError> for ProcError {
    fn from(_value: core::alloc::AllocError) -> Self {
        Self::Vm(VmError::Alloc)
    }
}

traced_from!(core::alloc::AllocError => ProcError);

/// Per-CPU state
pub struct Cpu {
    pub proc: Option<&'static Proc>,
    pub context: Context,
    pub num_off: isize,
    pub interrupts_enabled: bool,
}

impl Cpu {
    const fn new() -> Self {
        Self {
            proc: None,
            context: Context::new(),
            num_off: 0,
            interrupts_enabled: false,
        }
    }

    /// Locks this CPU by disabling interrupts.
    fn lock(&mut self, old_state: bool) -> InterruptLock {
        if self.num_off == 0 {
            self.interrupts_enabled = old_state;
        }
        self.num_off += 1;
        InterruptLock
    }

    /// Unlocks this CPU by enabling interrupts if appropriate.
    pub fn unlock(&mut self) {
        assert!(!interrupts::get(), "cpu unlock - interruptible");
        assert!(self.num_off >= 1, "cpu unlock");

        self.num_off -= 1;
        if self.num_off == 0 && self.interrupts_enabled {
            interrupts::enable();
        }
    }
}

/// Table of CPUs
pub struct CpuTable([UnsafeCell<Cpu>; NCPU]);

impl CpuTable {
    /// Creates a new CPU table.
    const fn new() -> Self {
        Self([const { UnsafeCell::new(Cpu::new()) }; NCPU])
    }
}

/// # Safety
/// `Cpu` contains an `UnsafeCell`, so it is not `Sync` by default. However, we ensure that each CPU
/// only accesses its own `Cpu` struct while interrupts are disabled, so it is safe to implement
/// `Sync` for `Cpu` and `CpuTable`.
unsafe impl Sync for CpuTable {}

/// A lock that releases the CPU lock when dropped.
#[derive(Debug)]
pub struct InterruptLock;

impl Drop for InterruptLock {
    fn drop(&mut self) {
        // # Safety: we are still holding the CPU lock
        unsafe { current_cpu().unlock() }
    }
}

/// Returns the hart id of the current CPU.
///
/// # Safety
/// Must be called with interrupts disabled to prevent race with process being moved to a different CPU.
#[inline]
pub unsafe fn current_id() -> usize {
    unsafe { tp::read() }
}

/// Returns a mutable pointer to the current CPU's [`Cpu`] struct.
///
/// # Safety
/// Must be called with interrupts disabled to prevent race with process being moved to a different CPU.
pub unsafe fn current_cpu() -> &'static mut Cpu {
    unsafe {
        assert!(!interrupts::get(), "mycpu interrupts enabled");
        let id = current_id();
        &mut *CPU_TABLE.0[id].get()
    }
}

/// Locks this CPU by disabling interrupts.
/// Returns an [`InterruptLock`] as the ownership and lifetime of the lock.
pub fn lock_current_cpu() -> InterruptLock {
    let old_state = interrupts::get();
    interrupts::disable();

    unsafe { current_cpu().lock(old_state) }
}

/// Returns a reference to this CPU's [`Proc`].
pub fn current_proc_opt() -> Option<&'static Proc> {
    let _lock = lock_current_cpu();

    let cpu = unsafe { current_cpu() };
    cpu.proc
}

/// Returns a reference to this CPU's [`Proc`].
/// It unwraps the option and panics if there is no current process.
pub fn current_proc() -> &'static Proc {
    current_proc_opt().expect("no current process")
}

/// Returns a shared reference to this CPU's [`Proc`] and exclusive reference to its underlying [`ProcData`].
pub fn current_proc_and_data_mut() -> (&'static Proc, &'static mut ProcData) {
    let proc = current_proc();
    // # Safety: we are the current proc
    let data = unsafe { proc.data_mut() };
    (proc, data)
}

/// Saved registers for kernel context switches.
#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct Context {
    pub ra: usize,
    pub sp: usize,

    // callee-saved
    pub s0: usize,
    pub s1: usize,
    pub s2: usize,
    pub s3: usize,
    pub s4: usize,
    pub s5: usize,
    pub s6: usize,
    pub s7: usize,
    pub s8: usize,
    pub s9: usize,
    pub s10: usize,
    pub s11: usize,
}

impl Context {
    pub const fn new() -> Self {
        Self {
            ra: 0,
            sp: 0,
            s0: 0,
            s1: 0,
            s2: 0,
            s3: 0,
            s4: 0,
            s5: 0,
            s6: 0,
            s7: 0,
            s8: 0,
            s9: 0,
            s10: 0,
            s11: 0,
        }
    }

    pub fn zero(&mut self) {
        self.ra = 0;
        self.sp = 0;
        self.s0 = 0;
        self.s1 = 0;
        self.s2 = 0;
        self.s3 = 0;
        self.s4 = 0;
        self.s5 = 0;
        self.s6 = 0;
        self.s7 = 0;
        self.s8 = 0;
        self.s9 = 0;
        self.s10 = 0;
        self.s11 = 0;
    }
}

/// Per-process data for the trap handling code in `trampoline.rs`.
/// Sits in a page by itself just under the trampoline page in the user page table. Not specially
/// mapped in the kernel page table. `uservec` in `trampoline.rs` saves user registers in the
/// trapframe, then initializes registers from the trapframe's kernel_sp, kernel_hartid,
/// kernel_satp, and jumps to kernel_trap. `usertrapret()` and `userret()` in `trampoline.rs` set up
/// the trapframe's `kernel_*`, restore user registers from the trapframe, switch to the user page
/// table, and enter user space. the trapframe includes callee-saved user registers like s0-s11
/// because the return-to-user path via usertrapret() doesn't return through the entire kernel call
/// stack.
#[derive(Debug, Clone)]
#[repr(C, align(4096))]
pub struct TrapFrame {
    /*   0 */ pub kernel_satp: usize, // kernel page table
    /*   8 */ pub kernel_sp: usize, // top of process's kernel stack
    /*  16 */ pub kernel_trap: usize, // usertrap()
    /*  24 */ pub epc: usize, // saved user program counter
    /*  32 */ pub kernel_hartid: usize, // saved kernel tp
    /*  40 */ pub ra: usize,
    /*  48 */ pub sp: usize,
    /*  56 */ pub gp: usize,
    /*  64 */ pub tp: usize,
    /*  72 */ pub t0: usize,
    /*  80 */ pub t1: usize,
    /*  88 */ pub t2: usize,
    /*  96 */ pub s0: usize,
    /* 104 */ pub s1: usize,
    /* 112 */ pub a0: usize,
    /* 120 */ pub a1: usize,
    /* 128 */ pub a2: usize,
    /* 136 */ pub a3: usize,
    /* 144 */ pub a4: usize,
    /* 152 */ pub a5: usize,
    /* 160 */ pub a6: usize,
    /* 168 */ pub a7: usize,
    /* 176 */ pub s2: usize,
    /* 184 */ pub s3: usize,
    /* 192 */ pub s4: usize,
    /* 200 */ pub s5: usize,
    /* 208 */ pub s6: usize,
    /* 216 */ pub s7: usize,
    /* 224 */ pub s8: usize,
    /* 232 */ pub s9: usize,
    /* 240 */ pub s10: usize,
    /* 248 */ pub s11: usize,
    /* 256 */ pub t3: usize,
    /* 264 */ pub t4: usize,
    /* 272 */ pub t5: usize,
    /* 280 */ pub t6: usize,
}

/// Next pid `alloc()` will give.
/// Pids start at 1 and are never reused.
static NEXT_PID: AtomicUsize = AtomicUsize::new(1);

/// Wrapper around usize to represent process IDs.
/// `0` marks an unused slot.
/// Constructed by `alloc` or `from_raw` only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Pid(usize);

impl Pid {
    /// Allocates a new PID by incrementing a global counter.
    pub fn alloc() -> Self {
        Pid(NEXT_PID.fetch_add(1, Ordering::Relaxed))
    }

    /// Returns the `Pid` for `raw` if it was previously allocated.
    /// This does not guarantee the process is alive.
    pub fn from_raw(raw: usize) -> Option<Self> {
        ((1..NEXT_PID.load(Ordering::Relaxed)).contains(&raw)).then_some(Self(raw))
    }
}

impl core::ops::Deref for Pid {
    type Target = usize;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl core::fmt::Display for Pid {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&self.0, f)
    }
}

/// Channel type for `sleep`/`wakeup`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// `proc.id` for `sleep()` / `wakeup()`.
    Proc(usize),
    /// System ticks
    Ticks,
    /// I/O buffer
    Buffer(usize),
    /// Lock
    Lock(usize),
    /// Log
    Log,
    /// Read end of pipe.
    PipeRead(usize),
    /// Write end of pipe.
    PipeWrite(usize),
    /// Network
    Network,
    /// Socket receive queue
    Socket(usize),
}

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcName([u8; MAX_PROC_NAME]);

impl ProcName {
    pub const EMPTY: Self = Self([0; MAX_PROC_NAME]);

    /// Creates a new Self by truncating the name at `PROC_NAME_LEN` and making sure the truncation
    /// does not split a UTF-8 character.
    /// The result is a valid UTF-8 byte array with 0 padding.
    pub const fn new(name: &str) -> Self {
        let mut len = if name.len() < MAX_PROC_NAME {
            name.len()
        } else {
            MAX_PROC_NAME
        };

        while !name.is_char_boundary(len) {
            len -= 1;
        }

        let mut bytes = [0; MAX_PROC_NAME];
        bytes
            .split_at_mut(len)
            .0
            .copy_from_slice(name.as_bytes().split_at(len).0);
        Self(bytes)
    }

    /// Recreates UTF-8 string from the byte array.
    fn as_str(&self) -> &str {
        let len = self.0.iter().position(|&b| b == 0).unwrap_or(MAX_PROC_NAME);
        let bytes = &self.0[..len];
        match str::from_utf8(bytes) {
            Ok(s) => s,
            // `Self::new` should not allow Err.
            Err(e) => str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or_default(),
        }
    }
}

impl core::ops::Deref for ProcName {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl core::fmt::Display for ProcName {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.pad(self.as_str())
    }
}

/// Process control block
#[derive(Debug)]
pub struct Proc {
    /// NOT `Pid`. Used for indexing in `PROC_TABLE` and matching parent-child relationships.
    pub id: usize,
    /// Size of process memory in bytes (virtual: lazy and COW pages included).
    /// Written only by the owning process, or by the kernel while no one else can run it.
    /// All accesses are Relaxed: the proc lock orders hand-offs between harts, and other readers
    /// may see a stale value.
    pub size: AtomicUsize,
    pub inner: SpinLock<ProcInner>,
    data: UnsafeCell<ProcData>,
}

/// Wire format of a proc shared with user space.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RawProc {
    pub size: u64,
    pub pid: u32,
    pub ppid: u32,
    pub name: ProcName,
    pub state: u8,
    pub killed: u8,
    pub kernel: u8,
    pub _pad: [u8; 5],
}

/// # Safety: only contains primitive type, padded to align to 8 bytes
unsafe impl Pod for RawProc {}

impl From<&Proc> for RawProc {
    fn from(value: &Proc) -> Self {
        let inner = value.inner.lock();

        // for unused procs, just return an empty struct
        if inner.state == ProcState::Unused {
            return Self::default();
        }

        let state = inner.state as u8;
        let pid = *inner.pid as u32;
        let killed = if inner.killed.is_some() { 1 } else { 0 };
        let name = inner.name;
        let kernel = if inner.kernel { 1 } else { 0 };
        let size = value.size.load(Ordering::Relaxed) as u64;
        drop(inner);

        let parent = { PROC_TABLE.parents.lock()[value.id] };

        let ppid = if let Some(parent_id) = parent {
            let parent = PROC_TABLE.get(parent_id);
            *parent.inner.lock().pid as u32
        } else {
            0
        };

        Self {
            size,
            pid,
            ppid,
            name,
            state,
            killed,
            kernel,
            ..Default::default()
        }
    }
}

/// The state of a process.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProcState {
    #[default]
    Unused = 0,
    Used = 1,
    Sleeping = 2,
    Runnable = 3,
    Running = 4,
    Zombie = 5,
}

impl ProcState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            ProcState::Unused => "unused",
            ProcState::Used => "used",
            ProcState::Sleeping => "sleeping",
            ProcState::Runnable => "runnable",
            ProcState::Running => "running",
            ProcState::Zombie => "zombie",
        }
    }
}

impl TryFrom<u8> for ProcState {
    type Error = ProcError;

    fn try_from(value: u8) -> core::result::Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Unused),
            1 => Ok(Self::Used),
            2 => Ok(Self::Sleeping),
            3 => Ok(Self::Runnable),
            4 => Ok(Self::Running),
            5 => Ok(Self::Zombie),
            _ => Err(ProcError::Sys(SysError::InvalidArgument)),
        }
    }
}

impl core::fmt::Display for ProcState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.pad(self.as_str())
    }
}

/// Why a process was killed.
/// Matches Linux kill signal encoding.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillCause {
    /// Interrupted via Ctrl-C
    Interrupt = 2,
    /// Illegal instruction or unknown exception
    IllegalInstruction = 4,
    /// Raised breakpoint via `ebreak`
    Breakpoint = 5,
    /// User `panic!()`
    Abort = 6,
    /// Misaligned instruction fetch or store
    BusError = 7,
    /// Explicit kill with no further reason
    Kill = 9,
    /// Page or access faults
    SegmentationFault = 11,
    /// Write to a pipe with no reader left
    BrokenPipe = 13,
    /// Polite stop request, `kill` tool's default
    Terminate = 15,
}

impl KillCause {
    pub const fn as_str(&self) -> &'static str {
        match self {
            KillCause::Interrupt => "interrupted",
            KillCause::IllegalInstruction => "illegal instruction",
            KillCause::Breakpoint => "breakpoint",
            KillCause::Abort => "aborted",
            KillCause::BusError => "bus error",
            KillCause::Kill => "killed",
            KillCause::SegmentationFault => "segmentation fault",
            KillCause::BrokenPipe => "broken pipe",
            KillCause::Terminate => "terminated",
        }
    }
}

impl TryFrom<u8> for KillCause {
    type Error = ProcError;

    fn try_from(value: u8) -> core::result::Result<Self, Self::Error> {
        match value {
            2 => Ok(Self::Interrupt),
            4 => Ok(Self::IllegalInstruction),
            5 => Ok(Self::Breakpoint),
            6 => Ok(Self::Abort),
            7 => Ok(Self::BusError),
            9 => Ok(Self::Kill),
            11 => Ok(Self::SegmentationFault),
            13 => Ok(Self::BrokenPipe),
            15 => Ok(Self::Terminate),
            _ => Err(ProcError::Sys(SysError::InvalidArgument)),
        }
    }
}

impl core::fmt::Display for KillCause {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.pad(self.as_str())
    }
}

/// How a process exited, as reported by `wait`.
///
/// On the wire, it is packed in a `u32`:
/// Bits 0–6 hold the kill cause, bits 8–15 hold the exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    Exited(u8),
    Killed(KillCause),
}

impl Default for ExitStatus {
    fn default() -> Self {
        Self::Exited(0)
    }
}

impl From<ExitStatus> for u32 {
    fn from(value: ExitStatus) -> Self {
        match value {
            ExitStatus::Exited(code) => (code as u32) << 8,
            ExitStatus::Killed(cause) => cause as u32,
        }
    }
}

impl TryFrom<u32> for ExitStatus {
    type Error = ProcError;

    fn try_from(value: u32) -> core::result::Result<Self, Self::Error> {
        let cause = value & 0x7f;
        if cause == 0 {
            // lower 8 bits must be clear
            ensure!(value & !0xFF00 == 0, SysError::InvalidArgument);
            Ok(Self::Exited((value >> 8) as u8))
        } else {
            // above bit 7 must be clear
            ensure!(value & !0x7f == 0, SysError::InvalidArgument);
            Ok(Self::Killed(KillCause::try_from(value as u8)?))
        }
    }
}

/// Public fields for Proc
///
/// Process lock must be held when accessing these.
#[derive(Debug, Default)]
pub struct ProcInner {
    /// Process state
    pub state: ProcState,
    /// If Some, sleeping on chan
    pub channel: Option<Channel>,
    /// If Some, a sleeping proc becomes runnable once TICKS reaches this value.
    pub wake_at: Option<usize>,
    /// If Some, have been killed
    pub killed: Option<KillCause>,
    /// Exit status to be returned to parent's wait
    pub xstate: ExitStatus,
    /// Process ID
    pub pid: Pid,
    /// Proc name (as long as `PROC_NAME_LEN`, and possibly NULL terminated)
    pub name: ProcName,
    /// Runs in kernel mode only: no user page table, trapframe or size.
    pub kernel: bool,
}

impl ProcInner {
    const fn new() -> Self {
        Self {
            state: ProcState::Unused,
            channel: None,
            wake_at: None,
            killed: None,
            xstate: ExitStatus::Exited(0),
            pid: Pid(0),
            name: ProcName::EMPTY,
            kernel: false,
        }
    }

    /// Records `cause` unless the process was already killed, and wakes it if sleeping.
    pub fn mark_killed(&mut self, cause: KillCause) {
        self.killed.get_or_insert(cause);

        if self.state == ProcState::Sleeping {
            self.state = ProcState::Runnable;
        }
    }
}

/// Private fields for Proc
#[derive(Debug, Default)]
pub struct ProcData {
    /// User page table
    pub pagetable: Option<Uvm>,
    /// Data page for trampoline
    pub trapframe: Option<Box<TrapFrame>>,
    /// swtch() here to run process
    pub context: Context,
    /// Open files
    pub open_files: [Option<File>; NOFILE],
    /// Current directory
    pub cwd: Inode,
}

impl ProcData {
    const fn new() -> Self {
        Self {
            pagetable: None,
            trapframe: None,
            context: Context::new(),
            open_files: [const { None }; NOFILE],
            cwd: Inode::new(0, 0, 0),
        }
    }

    /// Returns a reference to the trapframe.
    pub fn trapframe(&self) -> &TrapFrame {
        self.trapframe.as_ref().unwrap()
    }

    /// Returns a mutable reference to the trapframe.
    pub fn trapframe_mut(&mut self) -> &mut TrapFrame {
        self.trapframe.as_mut().unwrap()
    }

    /// Returns a reference to the user page table.
    pub fn pagetable(&self) -> &Uvm {
        self.pagetable.as_ref().unwrap()
    }

    /// Returns a mutable reference to the user page table.
    pub fn pagetable_mut(&mut self) -> &mut Uvm {
        self.pagetable.as_mut().unwrap()
    }

    /// Returns a mutable reference to both the pagetable and trapframe.
    pub fn pagetable_and_trapframe_mut(&mut self) -> (&mut Uvm, &mut TrapFrame) {
        (
            self.pagetable.as_mut().unwrap(),
            self.trapframe.as_mut().unwrap(),
        )
    }
}

impl Proc {
    const fn new(id: usize) -> Self {
        Self {
            id,
            size: AtomicUsize::new(0),
            inner: SpinLock::new(ProcInner::new(), "proc"),
            data: UnsafeCell::new(ProcData::new()),
        }
    }

    pub fn data(&self) -> &ProcData {
        unsafe { &*self.data.get() }
    }

    /// Returns a mutable reference to the process's data.
    ///
    /// # Safety
    /// The caller must ensure they have exclusive access to the `Proc`. This is true if either
    ///     1. it's the current proc (most cases) or
    ///     2. the proc's state hasn't been set to Runnable/Sleeping yet (fork, allocproc).
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn data_mut(&self) -> &mut ProcData {
        unsafe { &mut *self.data.get() }
    }

    /// Returns true if this process is the init process.
    pub fn is_init_proc(&self) -> bool {
        ptr::eq(self, *INIT_PROC.get().unwrap())
    }

    pub fn is_kernel_proc(&self) -> bool {
        self.data().pagetable.is_none()
    }

    /// Returns the cause if this process has been killed.
    ///
    /// Acquires and releases the proc lock.
    pub fn kill_cause(&self) -> Option<KillCause> {
        let inner = self.inner.lock();
        inner.killed
    }

    pub fn kstack(&self) -> KernelStack {
        KernelStack::for_slot(self.id)
    }

    /// Create a user page table using a given process's trapframe address, with no user memory,
    /// but with trampoline and trapframe pages.
    pub fn create_pagetable(&self) -> vm::Result<Uvm> {
        let mut uvm = Uvm::try_new()?;

        // Map the trampoline code (for system call returns) at the highest user virtual address.
        // Only the supervisor uses it, on the way to/from user space, so not PTE_U.
        if let Err(e) = uvm.map_pages(
            TRAMPOLINE.into(),
            (trampoline as *const () as usize).into(),
            PGSIZE,
            PTE_R | PTE_X,
        ) {
            uvm.free(0);
            err!(e);
        }

        // Map the trapframe page just below the trampoline page, for `trampoline.rs`.
        let data = self.data();
        if let Err(e) = uvm.map_pages(
            TRAPFRAME.into(),
            PA::from(data.trapframe() as *const _ as usize),
            PGSIZE,
            PTE_R | PTE_W,
        ) {
            uvm.unmap(TRAMPOLINE.into(), 1, false);
            uvm.free(0);
            err!(e);
        }

        Ok(uvm)
    }

    /// Free the process and the data attached to it (including user pages).
    pub fn free(&self, mut inner: SpinLockGuard<'_, ProcInner>) {
        // # Safety: we are the only ones with access to this proc
        let data = unsafe { self.data_mut() };

        if let Some(trapframe) = data.trapframe.take() {
            drop(trapframe);
        }

        if let Some(uvm) = data.pagetable.take() {
            uvm.proc_free(self.size.load(Ordering::Relaxed));
        }

        self.size.store(0, Ordering::Relaxed);
        inner.pid = Pid(0);
        inner.name = ProcName::EMPTY;
        inner.channel = None;
        inner.killed = None;
        inner.xstate = ExitStatus::Exited(0);
        inner.state = ProcState::Unused;
        inner.kernel = false;
    }

    /// Sets up this process's trapframe and user page table for running user code.
    /// It also sets the return address in the trapframe to `fork_ret`, so that when this process
    /// starts running, it will jump to `fork_ret`, which will return to user space.
    pub fn setup_user<'a>(
        &self,
        inner: SpinLockGuard<'a, ProcInner>,
    ) -> Result<SpinLockGuard<'a, ProcInner>> {
        // # Safety: the process is not yet runnable, so we are the only one accessing it
        let data = unsafe { self.data_mut() };

        // Allocate a trapframe page.
        match Box::<TrapFrame>::try_new_zeroed() {
            Ok(trapframe) => {
                data.trapframe.replace(unsafe { trapframe.assume_init() });
            }
            Err(e) => {
                self.free(inner);
                err!(e);
            }
        }

        // Allocate an empty user page table.
        match self.create_pagetable() {
            Ok(uvm) => {
                data.pagetable.replace(uvm);
            }
            Err(e) => {
                self.free(inner);
                err!(e);
            }
        }

        // Set up new context to start executing at fork_ret, which returns to user space.
        data.context.ra = fork_ret as *const () as usize;

        Ok(inner)
    }

    /// Sets up this process return address to kernel_thread_entry.
    /// The kernel thread entry will call the given function `f` in `s1`.
    pub fn setup_kernel<'a>(
        &self,
        mut inner: SpinLockGuard<'a, ProcInner>,
        f: Box<dyn FnOnce()>,
    ) -> SpinLockGuard<'a, ProcInner> {
        // # Safety: the process is not yet runnable, so we are the only one accessing it
        let data = unsafe { self.data_mut() };

        // Box<dyn FnOnce()> is a trait object so it requires a fat pointer: one usize for data and
        // another usize for the vtable. Since we are only passing a single usize, we need to re-box
        // the fat pointer which then becomes a thin pointer (Box<Box<dyn FnOnce()>>).
        let thin = Box::new(f);

        data.context.ra = kernel_thread_entry as *const () as usize;
        data.context.s1 = Box::into_raw(thin) as *const () as usize;

        // set the kernel thread marker
        inner.kernel = true;

        inner
    }
}

/// # Safety
/// `Proc` contains an `UnsafeCell`, so it is not `Sync` by default. However, we ensure that each
/// process's `ProcData` is only accessed by the owning/current CPU, so it is safe to implement
/// `Sync` for `Proc`.
unsafe impl Sync for Proc {}

/// Table of processes
pub struct ProcTable {
    pub table: [UnsafeCell<Proc>; NPROC],
    // instead of having a global mutex and individual parent fields on each proc, combining all
    // parents to one array guarded by a mutex is better.
    // parents[child.id] == Some(parent.id)
    pub parents: SpinLock<[Option<usize>; NPROC]>,
}

impl ProcTable {
    pub const fn new() -> Self {
        let mut table = [const { UnsafeCell::new(Proc::new(0)) }; NPROC];

        let mut i = 0;
        while i < NPROC {
            table[i].get_mut().id = i;
            i += 1;
        }

        Self {
            table,
            parents: SpinLock::new([None; NPROC], "parents"),
        }
    }

    /// Returns a reference to the process at the given index.
    pub fn get(&self, index: usize) -> &Proc {
        unsafe { &*self.table[index].get() }
    }

    /// Returns an iterator over all processes.
    pub fn iter(&self) -> impl Iterator<Item = &Proc> {
        (0..NPROC).map(|i| self.get(i))
    }

    /// Allocates a page for each process's kernel stack and maps it into the kernel page table.
    ///
    /// The page is mapped high in memory and followed by an invalid guard page.
    ///
    /// This is only called during KVM initialization, so the mutable reference is passed by the
    /// callee (`Kvm::make`).
    ///
    /// # Safety
    /// The caller must ensure that the kernel page table is not used concurrently.
    /// Which should be the case when initializing the page.
    pub unsafe fn map_stacks(&self, kvm: &mut Kvm) {
        for proc in self.iter() {
            // KernelStack already accounts for an unmapped guard page below each stack.
            let base_va = proc.kstack().bottom();

            for page in 0..NKSTACK_PAGES {
                // kstack pages are never freed.
                let pa = Page::try_new().expect("proc map stack kalloc");
                let va = base_va + page * PGSIZE;
                kvm.map(va, pa, PGSIZE, PTE_R | PTE_W);
            }
        }
    }

    /// Searches the process table for an `ProcState::Unused` proc.
    /// If found, return both proc and its inner mutex guard.
    pub fn alloc(&self) -> Result<(&Proc, SpinLockGuard<'_, ProcInner>)> {
        for proc in self.iter() {
            let mut inner = proc.inner.lock();

            if inner.state == ProcState::Unused {
                inner.pid = Pid::alloc();
                inner.state = ProcState::Used;

                let data = unsafe { proc.data_mut() };
                data.context.zero();
                data.context.sp = proc.kstack().top().as_usize();

                // SAFETY: slot is Unused and we hold its lock, nothing runs on its stack
                unsafe { proc.kstack().paint() };

                return Ok((proc, inner));
            }
        }

        err!(ProcError::OutOfProc)
    }

    /// Prints a process listing to the console.
    /// For debugging only, it does not lock to avoid creating more problems.
    pub unsafe fn dump(&self) {
        println!("");

        for proc in &self.table {
            let proc = unsafe { &*proc.get() };
            let inner = unsafe { proc.inner.get_mut_unchecked() };
            if inner.state == ProcState::Unused {
                continue;
            }

            println!("{} {:?} {}", inner.pid.0, inner.state, inner.name);
        }
    }
}

/// # Safety
/// `ProcTable` contains `UnsafeCell`s, so it is not `Sync` by default. However, individual `Proc`
/// entries are accessed through their own spinlocks, and the table itself is only mutated during
/// const initialization.
unsafe impl Sync for ProcTable {}

/// Sets up first user process.
pub fn user_init() {
    let (proc, mut inner) = PROC_TABLE
        .alloc()
        .expect("user_init: failed to allocate process");
    inner = proc
        .setup_user(inner)
        .expect("user_init: failed to setup process");

    INIT_PROC.initialize(|| Ok::<_, ()>(proc));

    // # Safety: during initialization, we are the only ones with access to this proc
    let data = unsafe { proc.data_mut() };

    data.cwd = Path::new("/").resolve().expect("root path to exist");

    inner.state = ProcState::Runnable;

    // inner lock is dropped
}

/// Spawns a kernel thread to run the given function `f`.
///
/// `f` can be any closure or function pointer that:
/// - is callable once (`FnOnce`)
/// - owns its captured data or only references `'static` data (no borrowed locals)
/// - only captures data that is safe to send across threads (`Send`)
///
/// To pass arguments, wrap the call in a `move` closure.
///
/// # Example
/// ```rust
/// // A plain function with no captures works directly.
/// fn say_hello() {
///     println!("hello");
/// }
/// spawn_kernel_thread(say_hello, "hello");
///
/// // Use a move closure to capture arguments.
/// fn print_x(x: i32) {
///     println!("{}", x);
/// }
/// let x = 5;
/// spawn_kernel_thread(move || print_x(x), "print x");
/// ```
pub fn spawn_kernel_thread<F>(f: F, name: &str)
where
    F: FnOnce() + Send + 'static,
{
    let (proc, inner) = PROC_TABLE
        .alloc()
        .expect("spawn_kernel_thread: failed to allocate process");

    let mut inner = proc.setup_kernel(inner, Box::new(f));

    let data = unsafe { proc.data_mut() };
    inner.name = ProcName::new(name);
    data.cwd = Path::new("/").resolve().expect("root path to exist");

    // this is not the best way to handle this, but we need some proc to clean after exitted kernel
    // threads. So init proc does the job for now.
    let init_id = INIT_PROC.get().unwrap().id;

    let mut parents = PROC_TABLE.parents.lock();
    parents[proc.id] = Some(init_id);

    inner.state = ProcState::Runnable;
}

/// Grows or shrinks user memory by `n` bytes.
/// The new size is reflected in `proc.size` and returned.
///
/// If `lazy` is set, positive change in `n` will update the process size but will not immediately
/// allocate memory. This memory will be allocated only when the process accesses it, causing a page
/// fault and invoking the lazy allocation logic in `trap.rs`.
///
/// # Safety
/// The caller must ensure exclusive access to the process's memory.
pub unsafe fn grow(n: isize, lazy: bool) -> Result<usize> {
    let (proc, data) = current_proc_and_data_mut();

    let mut size = proc.size.load(Ordering::Relaxed);

    if n > 0 {
        if lazy {
            // TODO: make sure page-aligned
            size += n as usize;
        } else {
            size = data
                .pagetable_mut()
                .alloc(size, size + (n as usize), PTE_W)?;
        }
    } else if n < 0 {
        let shrink = (-n) as usize;
        if shrink > size {
            err!(ProcError::InvalidSize);
        }

        size = data.pagetable_mut().dealloc(size, size - shrink);
    }

    proc.size.store(size, Ordering::Relaxed);
    Ok(size)
}

/// Crates a new process, copying the parent.
/// Sets up the child kernel stack to return as if from `fork()` system call.
pub fn fork() -> Result<Pid> {
    let (proc, data) = current_proc_and_data_mut();
    let name = proc.inner.lock().name;

    // allocate and setup new user process
    let (new_proc, mut new_inner) = PROC_TABLE.alloc()?;
    new_inner = new_proc.setup_user(new_inner)?;

    // # Safety: new_proc is not yet runnable, so we are the only ones with access to it
    let new_data = unsafe { new_proc.data_mut() };

    // copy user memory from parent to child
    let new_pagetable = new_data.pagetable_mut();
    let size = proc.size.load(Ordering::Relaxed);
    if let Err(e) = data.pagetable_mut().copy(new_pagetable, size) {
        new_proc.free(new_inner);
        err!(e);
    };
    new_proc.size.store(size, Ordering::Relaxed);

    // copy saved user registers
    let new_trapframe = new_data.trapframe_mut();
    let trapframe = data.trapframe();
    new_trapframe.clone_from(trapframe);

    // cause fork to return 0 in the child
    new_trapframe.a0 = 0;

    // increment reference counts on open file descriptors
    for (i, file) in data.open_files.iter_mut().enumerate() {
        if let Some(file) = file.as_mut() {
            new_data.open_files[i] = Some(file.dup());
        }
    }
    new_data.cwd = data.cwd.dup();

    new_inner.name = name;

    let pid = new_inner.pid;

    // drop new proc's lock here
    drop(new_inner);

    {
        let mut parents = PROC_TABLE.parents.lock();
        parents[new_proc.id] = Some(proc.id);
    }

    // re-acquire new proc's lock
    let mut new_inner = new_proc.inner.lock();
    new_inner.state = ProcState::Runnable;

    Ok(pid)
}

/// Passes `original`'s abandoned children to init.
pub fn reparent(original: &Proc, parents: &mut SpinLockGuard<'_, [Option<usize>; NPROC]>) {
    for proc in parents.iter_mut() {
        if *proc == Some(original.id) {
            *proc = Some(INIT_PROC.get().unwrap().id);
            wakeup(Channel::Proc(INIT_PROC.get().unwrap().id));
        }
    }
}

/// Exits the current process and does not return.
///
/// An exited process remains in the zombie state until its parent calls `wait`.
pub fn exit(status: ExitStatus) -> ! {
    let (proc, data) = current_proc_and_data_mut();
    assert!(!proc.is_init_proc(), "init exiting");

    // close all open files
    for file in &mut data.open_files {
        if let Some(mut file) = file.take() {
            file.close();
        }
    }

    {
        let _op = Operation::begin();
        let cwd = data.cwd.clone();
        cwd.put();
    }

    let mut parents = PROC_TABLE.parents.lock();

    if !proc.is_kernel_proc() {
        // give any children to init
        reparent(proc, &mut parents);

        // parent might be sleeping in `wait`
        let parent_id = parents[proc.id].expect("exit no parent");
        wakeup(Channel::Proc(parent_id));
    }

    let mut inner = proc.inner.lock();
    inner.xstate = status;
    inner.state = ProcState::Zombie;

    // unlock parents
    drop(parents);

    sched(inner, &mut data.context);

    unreachable!("zombie exit");
}

/// Waits for a child to exit, writes its exit status to `addr` unless null, and returns its pid.
///
/// # Errors
/// - `NoChildren`: the caller has no children.
/// - `Interrupted`:  the caller was killed while waiting.
/// - `Vm(..)`: `addr` is not writable. The child is not reaped and can be waited for again.
pub fn wait(addr: VA) -> Result<Pid> {
    let current_proc = current_proc();
    let current_id = current_proc.id;

    // analogous to wait_lock
    let mut parents = PROC_TABLE.parents.lock();

    loop {
        let mut have_kids = false;

        // Scan through table looking for exited children.
        for proc in PROC_TABLE.iter() {
            if parents[proc.id] == Some(current_id) {
                // make sure the child isn't still in exit() or swtch().
                let inner = proc.inner.lock();

                have_kids = true;

                if inner.state == ProcState::Zombie {
                    let pid = inner.pid.0;

                    if addr != 0 {
                        let xstate_bytes = &u32::from(inner.xstate).to_le_bytes();

                        // # Safety: we are the current proc
                        unsafe { current_proc.data_mut() }
                            .pagetable_mut()
                            .copy_to(xstate_bytes, addr)?;
                    }

                    // clear the parent relationship
                    parents[proc.id] = None;

                    proc.free(inner);

                    return Ok(Pid(pid));
                }
            }
        }

        if !have_kids {
            err!(SysError::NoChildren);
        }

        if current_proc.kill_cause().is_some() {
            err!(SysError::Interrupted);
        }

        // Wait for a child to exit.
        parents = sleep(Channel::Proc(current_id), parents);
    }
}

/// Per-CPU process scheduler.
/// Each CPU calls `scheduler` after setting itself up.
/// Scheduler never returns. It loops, doing:
///     - choose a process to run.
///     - swtch to start running that process.
///     - eventually that process transfers control via swtch back to the scheduler.
///
/// # Safety
/// Must be called with interrupts disabled.
pub unsafe fn scheduler() -> ! {
    // cpu does not change throughout the lifetime of the scheduler
    let cpu = unsafe { current_cpu() };

    cpu.proc.take();

    // SAFETY: interrupts are disabled, so hart cannot change.
    let hart = unsafe { current_id() };
    let boot = BootStack::for_hart(hart);

    // SAFETY: we are in scheduler's first frame, far above the margin.
    unsafe { boot.paint_margin() };

    loop {
        // The most recent process to run may have had interrupts turned off; enable them to avoid
        // a deadlock if all processes are waiting. Then, turn them off to avoid possible rece
        // between an interrupt and wfi.
        interrupts::enable();
        interrupts::disable();

        let mut found = false;

        for proc in PROC_TABLE.iter() {
            let mut inner = proc.inner.lock();

            if inner.state == ProcState::Runnable {
                // Switch to chosen process. It is the process's job to release its lock and then
                // reacquire it before jumping back to us.
                inner.state = ProcState::Running;
                cpu.proc.replace(proc);
                unsafe { swtch(&mut cpu.context, &proc.data().context) };

                // Process is done running for now.
                // It should have changed its p->state before coming back.
                cpu.proc.take();
                found = true;

                // Get everything we need before dropping the lock and reporting if needed.
                // SAFETY: proc just switched off and we hold the lock
                let margin_ok = unsafe { proc.kstack().check_margin() };
                let report = (inner.state == ProcState::Zombie)
                    .then(|| unsafe { proc.kstack().high_water() })
                    .flatten();
                let (pid, name) = (inner.pid, inner.name);

                drop(inner);

                if !margin_ok {
                    panic!(
                        "kstack of pid {} ({}) came too close to overflowing",
                        pid, name
                    );
                }

                if let Some(mark) = report {
                    println!(
                        "pid {} ({}): kstack high-water {} / {} bytes",
                        pid,
                        name,
                        mark,
                        KernelStack::SIZE
                    );
                }
            }
        }

        if !found {
            // nothing to run; stop running on this core until an interrupt.
            unsafe { asm!("wfi") };
        }

        // SAFETY: interrupts are off, so no trap frame can be written
        if !unsafe { boot.check_margin() } {
            panic!("boot stack of hart {hart} came too close to overflowing");
        }
    }
}

/// Switch to scheduler.
///
/// Must hold only `proc.inner` lock and have changed `proc.inner.state`.
///
/// Saves and restores `interrupts_enabled` because `interrupts_enabled` is a property of this
/// kernel thread, not this CPU.
/// It should be proc->intena and proc->noff, but that would break in the few places where a lock is
/// held but there's no process.
pub fn sched<'a>(
    proc_inner: SpinLockGuard<'a, ProcInner>,
    context: &mut Context,
) -> SpinLockGuard<'a, ProcInner> {
    let cpu = unsafe { current_cpu() };

    // make sure that interrupts are disabled and there are no nested locks.
    assert_eq!(cpu.num_off, 1, "sched locks");
    // make sure the process is not running before switch.
    assert_ne!(proc_inner.state, ProcState::Running, "sched running");

    // make sure that interrupts are disabled in the hardware.
    // this is to verify the software check done with num_off.
    assert!(!interrupts::get(), "sched interruptable");

    let interrupts_enabled = cpu.interrupts_enabled;
    unsafe { swtch(context, &cpu.context) };

    // get current cpu again since the process may have been moved to a different cpu.
    let cpu = unsafe { current_cpu() };
    cpu.interrupts_enabled = interrupts_enabled;

    proc_inner
}

/// Gives up the CPU for one scheduling round.
pub fn r#yield() {
    let (proc, data) = current_proc_and_data_mut();

    // proc lock will be held until after the call to the sched.
    let mut inner = proc.inner.lock();
    inner.state = ProcState::Runnable;

    sched(inner, &mut data.context);
}

/// Entry point for forked child process.
///
/// # Safety
/// This function is not called directly, but used as the return address for context switch.
pub unsafe fn fork_ret() {
    // This is atomic since multiple CPUs could schedule their first process simultaneously.
    static FIRST: AtomicBool = AtomicBool::new(true);

    // Still holding process lock from scheduler.
    unsafe { current_proc().inner.force_unlock() };

    if FIRST
        .compare_exchange(true, false, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        // file system initialization must be run in the context of a regular process (because it
        // calls sleep), and thus cannot be run from `main()`.
        fs::init(ROOTDEV);

        println!("\nexec init\n");

        // we can invoke `exec()` now that file system is initialized.
        match exec(&Path::new("/init"), &["init"]) {
            Ok(result) => {
                // # Safety: we are the current proc
                let trapframe = unsafe { current_proc().data_mut() }.trapframe_mut();
                trapframe.a0 = result;
            }
            Err(e) => panic!("fork_ret exec: {e}"),
        }
    }

    // return to user space, mimicking `usertrap()`'s return
    unsafe { usertrapret() };
}

/// Entry point for kernel threads.
///
/// # Safety
/// This function is not called directly, but used as the return address for context switch.
pub unsafe fn kernel_thread_entry() {
    // still holding process lock from scheduler.
    unsafe { current_proc().inner.force_unlock() };

    // retrieve function "pointer pointer" from s1.
    let f_ptr_ptr: usize;
    unsafe { asm!("mv {}, s1", out(reg) f_ptr_ptr) };

    // f_ptr_ptr is a thin pointer to a fat pointer to a trait object.
    // this Box::from_raw is re-creating a double pointer i.e. Box<Box<dyn FnOnce()>>.
    let f = unsafe { Box::from_raw(f_ptr_ptr as *mut Box<dyn FnOnce()>) };

    // run the thread function. both boxes are deref coerced into function automatically.
    f();

    // if the function returns, exit gracefully.
    // TODO: kernel threads have no parent, they will stay as zombie if they return.
    exit(ExitStatus::Exited(0));
}

/// Like `sleep`, but also wakes once `TICKS >= deadline`.
/// Caller should still check for condition and deadline, after being woken up.
pub fn sleep_until<T>(
    channel: Channel,
    deadline: Option<usize>,
    condition_lock: SpinLockGuard<'_, T>,
) -> SpinLockGuard<'_, T> {
    // To make sure the condition is not resolved before we sleep, we acquire proc's lock before
    // unlocking the condition's lock. `wakeup()` must also acquire proc's lock to resolve the
    // condition, which it cannot do before we release it.
    let condition_mutex;
    {
        let proc = current_proc();
        let mut inner = proc.inner.lock();

        condition_mutex = SpinLock::unlock(condition_lock);

        // go to sleep.
        inner.channel = Some(channel);
        inner.wake_at = deadline;
        inner.state = ProcState::Sleeping;

        // this is where we switch to scheduler (to another proc).
        // # Safety: we are the current proc
        let context = unsafe { &mut proc.data_mut().context };
        inner = sched(inner, context);
        // this is where we switch back to the original proc.

        inner.channel = None;
        inner.wake_at = None;
    } // drop inner lock

    // reacquire original lock.
    condition_mutex.lock()
}

/// Atomically releases a condition's lock and sleeps on channel.
/// Reacquires the condition's lock when awakened.
pub fn sleep<T>(channel: Channel, condition_lock: SpinLockGuard<'_, T>) -> SpinLockGuard<'_, T> {
    sleep_until(channel, None, condition_lock)
}

/// Wakes every sleeping proc (other than the caller) if `should_wake` returns true.
fn wakeup_when(should_wake: impl Fn(&ProcInner) -> bool) {
    // do not unwrap current proc here, since it might not exist if it is called from the
    // scheduler's context.
    let current_proc = current_proc_opt();

    for proc in PROC_TABLE.iter() {
        if current_proc.is_some_and(|p| ptr::eq(p, proc)) {
            continue;
        }

        let mut inner = proc.inner.lock();
        if inner.state == ProcState::Sleeping && should_wake(&inner) {
            inner.state = ProcState::Runnable;
        }
    }
}

/// Wakes up all processes sleeping on channel.
/// Must be called without any proc lock.
pub fn wakeup(channel: Channel) {
    wakeup_when(|p| p.channel == Some(channel));
}

/// Called once per tick. Wakes procs sleeping on Ticks channel, or has a wake_at condition and the
/// time has passed.
pub fn wakeup_ticks(now: usize) {
    wakeup_when(|p| p.channel == Some(Channel::Ticks) || p.wake_at.is_some_and(|t| t <= now));
}

/// Marks the user process as killed and wakes it up if sleeping.
/// The victim won't exit until it tries to return to user space (see `usertrap()` in trap.rs).
///
/// # Errors
/// - `NoProcess`: the process has exited.
/// - `NotPermitted`: `pid` is a kernel thread, which never returns to user space to exit.
pub fn kill(pid: Pid, cause: KillCause) -> Result<()> {
    for proc in PROC_TABLE.iter() {
        let mut inner = proc.inner.lock();
        if inner.state != ProcState::Unused && inner.pid == pid {
            if inner.kernel {
                err!(SysError::NotPermitted);
            }

            inner.mark_killed(cause);

            return Ok(());
        }
    }

    err!(SysError::NoProcess)
}

/// Copies from kernel to user space.
pub fn copy_to_user(src: &[u8], dst: VA) -> vm::Result<()> {
    // # Safety: we are the current proc
    unsafe { current_proc().data_mut() }
        .pagetable_mut()
        .copy_to(src, dst)
}

/// Copies from user to kernel space.
pub fn copy_from_user(src: VA, dst: &mut [u8]) -> vm::Result<()> {
    // # Safety: we are the current proc
    unsafe { current_proc().data_mut() }
        .pagetable_mut()
        .copy_from(src, dst)
}

/// Marker for plain-old-data ABI types.
///
/// # Safety
/// Implementors must be `repr(C)`, valid for any bit pattern, and contain no padding bytes.
pub unsafe trait Pod: Copy + Default {}

/// Copies a struct from kernel to user space.
pub fn copy_struct_to_user<T: Pod>(src: &T, dst: VA) -> vm::Result<()> {
    // Safety: Pod implementors are safe to reconstruct.
    let slice = unsafe { slice::from_raw_parts(src as *const T as *const u8, size_of::<T>()) };
    copy_to_user(slice, dst)
}

/// Copies a struct from user to kernel space.
pub fn copy_struct_from_user<T: Pod>(src: VA) -> vm::Result<T> {
    let mut dst = T::default();
    // Safety: Pod implementors are safe to reconstruct.
    let slice = unsafe { slice::from_raw_parts_mut(&mut dst as *mut T as *mut u8, size_of::<T>()) };
    copy_from_user(src, slice)?;
    Ok(dst)
}

/// Initializes the process table.
///
/// # Safety
/// Must be called only once during kernel initialization.
pub unsafe fn init() {
    // kstacks are derived from the slot id, so there is nothing to init.
    println!("proc init");
}
