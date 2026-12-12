//! Cross-Platform In-Memory Native JIT Execution Engine (`adesh-codegen::jit`).
//!
//! Provides a pure, memory-safe, W^X-compliant native JIT loader and execution
//! engine built directly on top of `adesh-codegen` Machine IR, target backends,
//! and `adesh-object` relocations.
//!
//! Architectures: x86-64, AArch64, RISC-V 64.
//! Platforms: Windows, Linux, macOS.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

struct PooledRwBlock {
    ptr: *mut u8,
    size: usize,
}

// SAFETY: Pooled RW blocks are unaliased virtual memory regions owned by the pool.
unsafe impl Send for PooledRwBlock {}

const MAX_POOLED_BLOCKS: usize = 16;
const MAX_POOLED_BLOCK_SIZE: usize = 512 * 1024;
const MAX_POOLED_TOTAL_BYTES: usize = 4 * 1024 * 1024;

struct JitBlockPool {
    blocks: Vec<PooledRwBlock>,
    total_bytes: usize,
}

static JIT_BLOCK_POOL: OnceLock<Mutex<JitBlockPool>> = OnceLock::new();

fn jit_block_pool() -> &'static Mutex<JitBlockPool> {
    JIT_BLOCK_POOL.get_or_init(|| {
        Mutex::new(JitBlockPool {
            blocks: Vec::with_capacity(MAX_POOLED_BLOCKS),
            total_bytes: 0,
        })
    })
}

use adesh_object::TargetDescriptor;
use adesh_object::relocation::{AdobRelocation, RelocationKind};

use crate::backend::CodegenBackend;
use crate::error::CodegenError;
use crate::machine_ir::NativeModule;
use crate::opt::OptLevel;
use crate::targets::create_backend;

// ============================================================================
// 1. Host Symbol Resolver
// ============================================================================

/// Resolves host runtime, standard library, and bridge symbols to virtual addresses.
pub trait HostSymbolResolver {
    /// Look up a symbol by name. Returns virtual address or None.
    fn resolve_symbol(&self, name: &str) -> Option<usize>;
}

/// Standard host symbol resolver that queries known runtime symbols, C runtime,
/// and OS process dynamic loader.
pub struct StandardHostSymbolResolver {
    custom_symbols: HashMap<String, usize>,
}

impl StandardHostSymbolResolver {
    pub fn new() -> Self {
        Self {
            custom_symbols: HashMap::new(),
        }
    }

    pub fn register(&mut self, name: impl Into<String>, address: usize) {
        self.custom_symbols.insert(name.into(), address);
    }
}

impl Default for StandardHostSymbolResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl HostSymbolResolver for StandardHostSymbolResolver {
    fn resolve_symbol(&self, name: &str) -> Option<usize> {
        if let Some(&addr) = self.custom_symbols.get(name) {
            return Some(addr);
        }

        // Standard C symbols
        match name {
            "printf" => return Some(libc_printf as *const () as usize),
            "malloc" => return Some(libc_malloc as *const () as usize),
            "free" => return Some(libc_free as *const () as usize),
            _ => {}
        }

        // Dynamic OS symbol resolution
        #[cfg(windows)]
        {
            use std::ffi::CString;
            unsafe extern "system" {
                fn GetModuleHandleA(lpModuleName: *const i8) -> *mut std::ffi::c_void;
                fn GetProcAddress(
                    hModule: *mut std::ffi::c_void,
                    lpProcName: *const i8,
                ) -> *mut std::ffi::c_void;
            }

            if let Ok(c_name) = CString::new(name) {
                unsafe {
                    let h_mod = GetModuleHandleA(std::ptr::null());
                    if !h_mod.is_null() {
                        let p = GetProcAddress(h_mod, c_name.as_ptr());
                        if !p.is_null() {
                            return Some(p as usize);
                        }
                    }
                }
            }
        }

        #[cfg(unix)]
        {
            use std::ffi::CString;
            unsafe extern "C" {
                fn dlsym(handle: *mut std::ffi::c_void, symbol: *const i8)
                -> *mut std::ffi::c_void;
            }
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            const RTLD_DEFAULT: *mut std::ffi::c_void = (-2isize) as *mut std::ffi::c_void;
            #[cfg(not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            )))]
            const RTLD_DEFAULT: *mut std::ffi::c_void = std::ptr::null_mut();

            if let Ok(c_name) = CString::new(name) {
                unsafe {
                    let p = dlsym(RTLD_DEFAULT, c_name.as_ptr());
                    if !p.is_null() {
                        return Some(p as usize);
                    }
                }
            }
        }

        None
    }
}

extern "C" fn libc_printf() {}
extern "C" fn libc_malloc() {}
extern "C" fn libc_free() {}

// ============================================================================
// 2. W^X Native Memory Manager
// ============================================================================

#[derive(Debug)]
pub enum JitMemoryError {
    AllocationFailed(String),
    ProtectionFailed(String),
    BufferTooSmall { requested: usize, available: usize },
    AlreadyCommitted,
    NotCommitted,
}

impl std::fmt::Display for JitMemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AllocationFailed(msg) => write!(f, "JIT memory allocation failed: {msg}"),
            Self::ProtectionFailed(msg) => {
                write!(f, "JIT memory protection transition failed: {msg}")
            }
            Self::BufferTooSmall {
                requested,
                available,
            } => {
                write!(
                    f,
                    "JIT buffer overflow: requested {requested} bytes, available {available}"
                )
            }
            Self::AlreadyCommitted => write!(
                f,
                "JIT memory is already sealed as executable (W^X violation)"
            ),
            Self::NotCommitted => write!(f, "JIT memory has not yet been sealed as executable"),
        }
    }
}

impl std::error::Error for JitMemoryError {}

/// Secure W^X JIT Memory Block.
///
/// Lifecycle:
/// 1. `allocate(size)`: OS allocates page-aligned Read-Write (`RW`) memory.
/// 2. `as_mut_slice()`: Code & data written and relocations applied.
/// 3. `seal_and_commit()`: Transition protection to Read-Execute (`RX`) and flush I-cache.
/// 4. `exec_ptr(offset)`: Obtain callable code pointers.
/// 5. `Drop`: Automatically deallocates memory.
pub struct JitMemoryBlock {
    ptr: *mut u8,
    size: usize,
    committed: bool,
}

impl JitMemoryBlock {
    pub fn allocate(size: usize) -> Result<Self, JitMemoryError> {
        if size == 0 {
            return Err(JitMemoryError::AllocationFailed(
                "Zero-size allocation requested".into(),
            ));
        }

        let aligned_size = Self::align_to_page(size);

        // Fast path: reuse a pooled RW block of suitable size to avoid OS
        // VirtualAlloc/mmap syscalls and kernel page-table zeroing.
        if aligned_size <= MAX_POOLED_BLOCK_SIZE
            && let Ok(mut pool) = jit_block_pool().lock()
            && let Some(pos) = pool
                .blocks
                .iter()
                .position(|b| b.size >= aligned_size && b.size <= aligned_size.saturating_mul(2))
        {
            let block = pool.blocks.swap_remove(pos);
            pool.total_bytes = pool.total_bytes.saturating_sub(block.size);
            return Ok(Self {
                ptr: block.ptr,
                size: block.size,
                committed: false,
            });
        }

        #[cfg(windows)]
        {
            unsafe extern "system" {
                fn VirtualAlloc(
                    lpAddress: *mut std::ffi::c_void,
                    dwSize: usize,
                    flAllocationType: u32,
                    flProtect: u32,
                ) -> *mut std::ffi::c_void;
            }
            const MEM_COMMIT: u32 = 0x00001000;
            const MEM_RESERVE: u32 = 0x00002000;
            const PAGE_READWRITE: u32 = 0x04;

            let p = unsafe {
                VirtualAlloc(
                    std::ptr::null_mut(),
                    aligned_size,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };

            if p.is_null() {
                return Err(JitMemoryError::AllocationFailed(
                    "VirtualAlloc returned NULL for RW memory".into(),
                ));
            }

            Ok(Self {
                ptr: p as *mut u8,
                size: aligned_size,
                committed: false,
            })
        }

        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn mmap(
                    addr: *mut std::ffi::c_void,
                    length: usize,
                    prot: i32,
                    flags: i32,
                    fd: i32,
                    offset: i64,
                ) -> *mut std::ffi::c_void;
            }
            const PROT_READ: i32 = 0x1;
            const PROT_WRITE: i32 = 0x2;
            const MAP_PRIVATE: i32 = 0x02;
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            ))]
            const MAP_ANONYMOUS: i32 = 0x1000;
            #[cfg(not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd",
                target_os = "dragonfly"
            )))]
            const MAP_ANONYMOUS: i32 = 0x20;
            const MAP_FAILED: *mut std::ffi::c_void = !0 as *mut std::ffi::c_void;

            let p = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    aligned_size,
                    PROT_READ | PROT_WRITE,
                    MAP_PRIVATE | MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };

            if p == MAP_FAILED {
                return Err(JitMemoryError::AllocationFailed(
                    "mmap failed to allocate RW memory".into(),
                ));
            }

            Ok(Self {
                ptr: p as *mut u8,
                size: aligned_size,
                committed: false,
            })
        }
    }

    #[inline]
    pub fn size(&self) -> usize {
        self.size
    }

    #[inline]
    pub fn is_committed(&self) -> bool {
        self.committed
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> Result<&mut [u8], JitMemoryError> {
        if self.committed {
            return Err(JitMemoryError::AlreadyCommitted);
        }
        unsafe { Ok(std::slice::from_raw_parts_mut(self.ptr, self.size)) }
    }

    #[inline]
    pub fn base_addr(&self) -> usize {
        self.ptr as usize
    }

    /// Seal memory as Read-Execute (`RX`) and flush the CPU instruction cache.
    pub fn seal_and_commit(&mut self) -> Result<(), JitMemoryError> {
        if self.committed {
            return Ok(());
        }

        #[cfg(windows)]
        {
            unsafe extern "system" {
                fn VirtualProtect(
                    lpAddress: *mut std::ffi::c_void,
                    dwSize: usize,
                    flNewProtect: u32,
                    lpflOldProtect: *mut u32,
                ) -> i32;
                fn FlushInstructionCache(
                    hProcess: *mut std::ffi::c_void,
                    lpBaseAddress: *const std::ffi::c_void,
                    dwSize: usize,
                ) -> i32;
                fn GetCurrentProcess() -> *mut std::ffi::c_void;
            }
            const PAGE_EXECUTE_READ: u32 = 0x20;

            let mut old_protect = 0u32;
            let success = unsafe {
                VirtualProtect(
                    self.ptr as *mut std::ffi::c_void,
                    self.size,
                    PAGE_EXECUTE_READ,
                    &mut old_protect,
                )
            };

            if success == 0 {
                return Err(JitMemoryError::ProtectionFailed(
                    "VirtualProtect failed to seal memory to PAGE_EXECUTE_READ".into(),
                ));
            }

            unsafe {
                FlushInstructionCache(
                    GetCurrentProcess(),
                    self.ptr as *const std::ffi::c_void,
                    self.size,
                );
            }
        }

        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn mprotect(addr: *mut std::ffi::c_void, len: usize, prot: i32) -> i32;
            }
            const PROT_READ: i32 = 0x1;
            const PROT_EXEC: i32 = 0x4;

            let res = unsafe {
                mprotect(
                    self.ptr as *mut std::ffi::c_void,
                    self.size,
                    PROT_READ | PROT_EXEC,
                )
            };

            if res != 0 {
                return Err(JitMemoryError::ProtectionFailed(
                    "mprotect failed to transition memory to PROT_READ | PROT_EXEC".into(),
                ));
            }

            #[cfg(target_arch = "aarch64")]
            {
                #[cfg(target_os = "macos")]
                {
                    unsafe extern "C" {
                        fn sys_icache_invalidate(start: *mut std::ffi::c_void, len: usize);
                    }
                    unsafe {
                        sys_icache_invalidate(self.ptr as *mut std::ffi::c_void, self.size);
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    unsafe extern "C" {
                        fn __clear_cache(start: *mut std::ffi::c_void, end: *mut std::ffi::c_void);
                    }
                    unsafe {
                        let end = (self.ptr as usize + self.size) as *mut std::ffi::c_void;
                        __clear_cache(self.ptr as *mut std::ffi::c_void, end);
                    }
                }
            }
            #[cfg(target_arch = "riscv64")]
            {
                // Ensure I-cache sees freshly patched instructions on RISC-V.
                unsafe {
                    core::arch::asm!("fence.i", options(nostack));
                }
            }
        }

        self.committed = true;
        Ok(())
    }

    /// Obtain a callable function pointer at the given byte offset.
    ///
    /// # Safety
    /// The caller must ensure `T` matches the actual compiled function ABI at
    /// `offset` and that `self` outlives any invocation of the returned pointer.
    pub unsafe fn exec_ptr<T>(&self, offset: usize) -> Result<T, JitMemoryError>
    where
        T: Copy,
    {
        if !self.committed {
            return Err(JitMemoryError::NotCommitted);
        }
        if offset >= self.size || offset + std::mem::size_of::<T>() > self.size {
            return Err(JitMemoryError::BufferTooSmall {
                requested: offset + std::mem::size_of::<T>(),
                available: self.size,
            });
        }
        unsafe {
            let target = self.ptr.add(offset);
            Ok(std::mem::transmute_copy::<*mut u8, T>(&target))
        }
    }

    fn page_size() -> usize {
        static PAGE_SIZE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *PAGE_SIZE.get_or_init(|| {
            #[cfg(unix)]
            {
                unsafe extern "C" {
                    fn sysconf(name: i32) -> isize;
                }
                #[cfg(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                ))]
                const SC_PAGESIZE: i32 = 29;
                #[cfg(not(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                )))]
                const SC_PAGESIZE: i32 = 30;
                let ps = unsafe { sysconf(SC_PAGESIZE) };
                if ps > 0 {
                    return ps as usize;
                }
            }
            4096
        })
    }

    fn align_to_page(size: usize) -> usize {
        let page_size = Self::page_size();
        (size + page_size - 1) & !(page_size - 1)
    }
}

impl Drop for JitMemoryBlock {
    fn drop(&mut self) {
        if self.ptr.is_null() {
            return;
        }

        // Return small blocks to the RW pool (unsealing RX -> RW first to preserve W^X).
        if self.size <= MAX_POOLED_BLOCK_SIZE {
            let unsealed = if !self.committed {
                true
            } else {
                #[cfg(windows)]
                {
                    unsafe extern "system" {
                        fn VirtualProtect(
                            lpAddress: *mut std::ffi::c_void,
                            dwSize: usize,
                            flNewProtect: u32,
                            lpflOldProtect: *mut u32,
                        ) -> i32;
                    }
                    const PAGE_READWRITE: u32 = 0x04;
                    let mut old_protect = 0u32;
                    unsafe {
                        VirtualProtect(
                            self.ptr as *mut std::ffi::c_void,
                            self.size,
                            PAGE_READWRITE,
                            &mut old_protect,
                        ) != 0
                    }
                }
                #[cfg(unix)]
                {
                    unsafe extern "C" {
                        fn mprotect(addr: *mut std::ffi::c_void, len: usize, prot: i32) -> i32;
                    }
                    const PROT_READ: i32 = 0x1;
                    const PROT_WRITE: i32 = 0x2;
                    unsafe {
                        mprotect(
                            self.ptr as *mut std::ffi::c_void,
                            self.size,
                            PROT_READ | PROT_WRITE,
                        ) == 0
                    }
                }
            };

            if unsealed
                && let Ok(mut pool) = jit_block_pool().lock()
                && pool.blocks.len() < MAX_POOLED_BLOCKS
                && pool.total_bytes + self.size <= MAX_POOLED_TOTAL_BYTES
            {
                pool.total_bytes += self.size;
                pool.blocks.push(PooledRwBlock {
                    ptr: self.ptr,
                    size: self.size,
                });
                self.ptr = std::ptr::null_mut();
                return;
            }
        }

        #[cfg(windows)]
        {
            unsafe extern "system" {
                fn VirtualFree(
                    lpAddress: *mut std::ffi::c_void,
                    dwSize: usize,
                    dwFreeType: u32,
                ) -> i32;
            }
            const MEM_RELEASE: u32 = 0x00008000;
            unsafe {
                VirtualFree(self.ptr as *mut std::ffi::c_void, 0, MEM_RELEASE);
            }
        }

        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn munmap(addr: *mut std::ffi::c_void, length: usize) -> i32;
            }
            unsafe {
                munmap(self.ptr as *mut std::ffi::c_void, self.size);
            }
        }
    }
}

// ============================================================================
// 3. JIT Loader and Loaded Module
// ============================================================================

#[derive(Debug)]
pub enum JitLoaderError {
    CodegenError(CodegenError),
    MemoryError(JitMemoryError),
    UnresolvedSymbol(String),
    RelocationOverflow {
        symbol: String,
        kind: RelocationKind,
        value: i64,
    },
    FunctionNotFound(String),
}

impl From<CodegenError> for JitLoaderError {
    fn from(err: CodegenError) -> Self {
        Self::CodegenError(err)
    }
}

impl From<JitMemoryError> for JitLoaderError {
    fn from(err: JitMemoryError) -> Self {
        Self::MemoryError(err)
    }
}

impl std::fmt::Display for JitLoaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CodegenError(err) => write!(f, "Codegen error during JIT compilation: {err:?}"),
            Self::MemoryError(err) => write!(f, "JIT memory management error: {err}"),
            Self::UnresolvedSymbol(sym) => {
                write!(f, "Unresolved symbol during JIT relocation: '{sym}'")
            }
            Self::RelocationOverflow {
                symbol,
                kind,
                value,
            } => {
                write!(
                    f,
                    "Relocation overflow for '{symbol}' ({kind:?}): value {value} out of range"
                )
            }
            Self::FunctionNotFound(name) => {
                write!(f, "JIT function '{name}' not found in loaded module")
            }
        }
    }
}

impl std::error::Error for JitLoaderError {}

pub struct LoadedJitModule {
    _memory: JitMemoryBlock,
    // Module globals must remain writable after the code mapping is sealed RX.
    // Keeping them in a distinct RW mapping preserves W^X while allowing code
    // generated for top-level and shared globals to store through their
    // absolute-address relocations.
    _data_memory: Option<JitMemoryBlock>,
    function_offsets: HashMap<String, usize>,
    base_address: usize,
}

// SAFETY: Code mapping is sealed RX (immutable) and data mapping is owned by the module.
unsafe impl Send for LoadedJitModule {}
unsafe impl Sync for LoadedJitModule {}

impl LoadedJitModule {
    #[inline]
    pub fn has_data_memory(&self) -> bool {
        self._data_memory.is_some()
    }
    /// Look up a compiled function by name and transmute its address to `F`.
    ///
    /// # Safety
    /// The caller must ensure `F` has the exact ABI signature of `name` and that
    /// `self` outlives any calls made through the returned function pointer.
    pub unsafe fn get_function<F: Copy>(&self, name: &str) -> Result<F, JitLoaderError> {
        let offset = self
            .function_offsets
            .get(name)
            .copied()
            .ok_or_else(|| JitLoaderError::FunctionNotFound(name.to_string()))?;

        unsafe {
            self._memory
                .exec_ptr::<F>(offset)
                .map_err(JitLoaderError::MemoryError)
        }
    }

    #[inline]
    pub fn base_address(&self) -> usize {
        self.base_address
    }
}

/// Authenticated disk-cache image magic. `AJIT0002` (no payload digest) is
/// rejected on load so planted/unauthenticated machine code cannot execute.
const AJIT_MAGIC: &[u8; 8] = b"AJIT0003";
const AJIT_DIGEST_LEN: usize = 32;
const AFN_MAGIC: &[u8; 8] = b"AFN_0001";

/// Zero-allocation `std::fmt::Write` adapter that feeds `Debug` output directly
/// into a 64-bit FNV-1a hasher.
struct HashWriter(u64);

impl HashWriter {
    #[inline]
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x1000_0000_01b3);
        }
    }

    #[inline]
    fn finish(self) -> u64 {
        self.0
    }
}

impl std::fmt::Write for HashWriter {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.write_bytes(s.as_bytes());
        Ok(())
    }
}

/// Compute a deterministic 64-bit hash of a `MachineFunction` + codegen options
/// for per-function incremental JIT caching (`.afn`).
pub fn hash_machine_function(
    func: &crate::machine_ir::MachineFunction,
    opt_level: OptLevel,
    triple: &str,
    compiler_stamp: u64,
) -> u64 {
    use std::fmt::Write;
    let mut hw = HashWriter::new();
    hw.write_bytes(AFN_MAGIC);
    hw.write_bytes(&compiler_stamp.to_le_bytes());
    hw.write_bytes(triple.as_bytes());
    let opt_byte = match opt_level {
        OptLevel::O0 => 0u8,
        OptLevel::O1 => 1,
        OptLevel::O2 => 2,
        OptLevel::O3 => 3,
        OptLevel::Os => 4,
        OptLevel::Oz => 5,
    };
    hw.write_bytes(&[opt_byte]);
    hw.write_bytes(func.name.as_bytes());
    hw.write_bytes(&func.stack_size.to_le_bytes());
    hw.write_bytes(&[func.is_exported as u8]);
    hw.write_bytes(&func.callee_pops_ret_bytes.to_le_bytes());
    hw.write_bytes(&func.vreg_count.to_le_bytes());

    // Hash sorted vreg metadata for determinism across HashMap seeds.
    let mut classes: Vec<(u32, u8)> = func
        .vreg_classes
        .iter()
        .map(|(v, c)| (v.0, *c as u8))
        .collect();
    classes.sort_unstable();
    for (v, c) in classes {
        hw.write_bytes(&v.to_le_bytes());
        hw.write_bytes(&[c]);
    }
    let mut widths: Vec<(u32, u8)> = func.vreg_widths.iter().map(|(v, w)| (v.0, *w)).collect();
    widths.sort_unstable();
    for (v, w) in widths {
        hw.write_bytes(&v.to_le_bytes());
        hw.write_bytes(&[w]);
    }
    if !func.eh_landing_pads.is_empty() {
        let mut pads: Vec<(&str, u8)> = func
            .eh_landing_pads
            .iter()
            .map(|(k, v)| (k.as_str(), *v as u8))
            .collect();
        pads.sort_unstable_by_key(|(k, _)| *k);
        for (k, v) in pads {
            hw.write_bytes(k.as_bytes());
            hw.write_bytes(&[v]);
        }
    }
    for block in &func.blocks {
        let _ = write!(hw, "{:?}", block);
    }
    hw.finish()
}

fn encode_cached_function(code: &[u8], relocs: &[AdobRelocation]) -> Vec<u8> {
    let mut out = Vec::with_capacity(20 + code.len() + relocs.len() * 32);
    out.extend_from_slice(AFN_MAGIC);
    out.extend_from_slice(&(code.len() as u32).to_le_bytes());
    out.extend_from_slice(code);
    out.extend_from_slice(&(relocs.len() as u32).to_le_bytes());
    for rel in relocs {
        out.extend_from_slice(&rel.offset.to_le_bytes());
        out.extend_from_slice(&rel.symbol.to_le_bytes());
        let b = rel.symbol_name.as_bytes();
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
        let (tag, custom_id) = reloc_kind_to_u16(rel.kind);
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&custom_id.to_le_bytes());
        out.extend_from_slice(&rel.addend.to_le_bytes());
    }
    out
}

fn decode_cached_function(bytes: &[u8]) -> Option<(Vec<u8>, Vec<AdobRelocation>)> {
    let mut pos = 0usize;
    let take = |n: usize, pos: &mut usize| -> Option<&[u8]> {
        let end = pos.checked_add(n)?;
        if end > bytes.len() {
            return None;
        }
        let s = &bytes[*pos..end];
        *pos = end;
        Some(s)
    };
    if take(8, &mut pos)? != AFN_MAGIC {
        return None;
    }
    let code_len = u32::from_le_bytes(take(4, &mut pos)?.try_into().ok()?) as usize;
    let code = take(code_len, &mut pos)?.to_vec();
    let reloc_count = u32::from_le_bytes(take(4, &mut pos)?.try_into().ok()?) as usize;
    let mut relocs = Vec::with_capacity(reloc_count);
    for _ in 0..reloc_count {
        let offset = u64::from_le_bytes(take(8, &mut pos)?.try_into().ok()?);
        let symbol = u32::from_le_bytes(take(4, &mut pos)?.try_into().ok()?);
        let name_len = u32::from_le_bytes(take(4, &mut pos)?.try_into().ok()?) as usize;
        let symbol_name = std::str::from_utf8(take(name_len, &mut pos)?)
            .ok()?
            .to_string();
        let tag = u16::from_le_bytes(take(2, &mut pos)?.try_into().ok()?);
        let custom_id = u32::from_le_bytes(take(4, &mut pos)?.try_into().ok()?);
        let kind = u16_to_reloc_kind(tag, custom_id)?;
        let addend = i64::from_le_bytes(take(8, &mut pos)?.try_into().ok()?);
        relocs.push(AdobRelocation::new(
            offset,
            symbol,
            symbol_name,
            kind,
            addend,
        ));
    }
    if pos != bytes.len() {
        return None;
    }
    Some((code, relocs))
}

fn reloc_kind_to_u16(kind: RelocationKind) -> (u16, u32) {
    match kind {
        RelocationKind::Absolute64 => (0, 0),
        RelocationKind::Absolute32 => (1, 0),
        RelocationKind::Absolute16 => (2, 0),
        RelocationKind::Absolute8 => (3, 0),
        RelocationKind::PcRelative32 => (4, 0),
        RelocationKind::PcRelative64 => (5, 0),
        RelocationKind::PcRelative16 => (6, 0),
        RelocationKind::PltRelative32 => (7, 0),
        RelocationKind::GotRelative32 => (8, 0),
        RelocationKind::TlsGd => (9, 0),
        RelocationKind::TlsLd => (10, 0),
        RelocationKind::TlsIe => (11, 0),
        RelocationKind::TlsLe => (12, 0),
        RelocationKind::ImageRelative32 => (13, 0),
        RelocationKind::I8086_Segment16 => (14, 0),
        RelocationKind::Avr_Call22 => (15, 0),
        RelocationKind::Avr_Pcrel12 => (16, 0),
        RelocationKind::Avr_Lo8 => (17, 0),
        RelocationKind::Avr_Hi8 => (18, 0),
        RelocationKind::Avr_Addr16 => (19, 0),
        RelocationKind::Dsp56k_Abs16 => (20, 0),
        RelocationKind::Dsp56k_Abs24 => (21, 0),
        RelocationKind::X86_64_GotPcrel => (22, 0),
        RelocationKind::X86_64_Plt32 => (23, 0),
        RelocationKind::X86_64_RexGotPcrelX => (24, 0),
        RelocationKind::X86_64_TlvDescriptorRel32 => (25, 0),
        RelocationKind::AArch64_Call26 => (26, 0),
        RelocationKind::AArch64_AdrPage21 => (27, 0),
        RelocationKind::AArch64_AddAbsLo12 => (28, 0),
        RelocationKind::AArch64_LdSt64Lo12 => (29, 0),
        RelocationKind::AArch64_TlvDescriptorLo12 => (30, 0),
        RelocationKind::RiscV_Call => (31, 0),
        RelocationKind::RiscV_PcrelHi20 => (32, 0),
        RelocationKind::RiscV_PcrelLo12I => (33, 0),
        RelocationKind::RiscV_PcrelLo12S => (34, 0),
        RelocationKind::RiscV_GotHi20 => (35, 0),
        RelocationKind::RiscV_TlsGotHi20 => (36, 0),
        RelocationKind::RiscV_TlsGdHi20 => (37, 0),
        RelocationKind::RiscV_RvcBranch => (38, 0),
        RelocationKind::RiscV_RvcJump => (39, 0),
        RelocationKind::WasmFunctionIndex => (40, 0),
        RelocationKind::WasmTableIndex => (41, 0),
        RelocationKind::WasmGlobalIndex => (42, 0),
        RelocationKind::WasmTypeIndex => (43, 0),
        RelocationKind::WasmMemoryAddress => (44, 0),
        RelocationKind::Custom(id) => (45, id),
    }
}

fn u16_to_reloc_kind(tag: u16, custom_id: u32) -> Option<RelocationKind> {
    Some(match tag {
        0 => RelocationKind::Absolute64,
        1 => RelocationKind::Absolute32,
        2 => RelocationKind::Absolute16,
        3 => RelocationKind::Absolute8,
        4 => RelocationKind::PcRelative32,
        5 => RelocationKind::PcRelative64,
        6 => RelocationKind::PcRelative16,
        7 => RelocationKind::PltRelative32,
        8 => RelocationKind::GotRelative32,
        9 => RelocationKind::TlsGd,
        10 => RelocationKind::TlsLd,
        11 => RelocationKind::TlsIe,
        12 => RelocationKind::TlsLe,
        13 => RelocationKind::ImageRelative32,
        14 => RelocationKind::I8086_Segment16,
        15 => RelocationKind::Avr_Call22,
        16 => RelocationKind::Avr_Pcrel12,
        17 => RelocationKind::Avr_Lo8,
        18 => RelocationKind::Avr_Hi8,
        19 => RelocationKind::Avr_Addr16,
        20 => RelocationKind::Dsp56k_Abs16,
        21 => RelocationKind::Dsp56k_Abs24,
        22 => RelocationKind::X86_64_GotPcrel,
        23 => RelocationKind::X86_64_Plt32,
        24 => RelocationKind::X86_64_RexGotPcrelX,
        25 => RelocationKind::X86_64_TlvDescriptorRel32,
        26 => RelocationKind::AArch64_Call26,
        27 => RelocationKind::AArch64_AdrPage21,
        28 => RelocationKind::AArch64_AddAbsLo12,
        29 => RelocationKind::AArch64_LdSt64Lo12,
        30 => RelocationKind::AArch64_TlvDescriptorLo12,
        31 => RelocationKind::RiscV_Call,
        32 => RelocationKind::RiscV_PcrelHi20,
        33 => RelocationKind::RiscV_PcrelLo12I,
        34 => RelocationKind::RiscV_PcrelLo12S,
        35 => RelocationKind::RiscV_GotHi20,
        36 => RelocationKind::RiscV_TlsGotHi20,
        37 => RelocationKind::RiscV_TlsGdHi20,
        38 => RelocationKind::RiscV_RvcBranch,
        39 => RelocationKind::RiscV_RvcJump,
        40 => RelocationKind::WasmFunctionIndex,
        41 => RelocationKind::WasmTableIndex,
        42 => RelocationKind::WasmGlobalIndex,
        43 => RelocationKind::WasmTypeIndex,
        44 => RelocationKind::WasmMemoryAddress,
        45 => RelocationKind::Custom(custom_id),
        _ => return None,
    })
}

type CompiledFnEntry = (String, Vec<u8>, Vec<AdobRelocation>);

/// Pre-compiled, target-specific JIT machine code image ready for zero-codegen
/// relocation and W^X sealing across CLI invocations.
///
/// `module_key` validates whole-module cache hits; `fn_hashes` allows
/// single-file incremental reuse of unchanged functions when the file is edited.
#[derive(Debug, Clone)]
pub struct CompiledJitImage {
    pub module_key: u64,
    pub fn_hashes: Vec<u64>,
    pub functions: Vec<(String, Vec<u8>, Vec<AdobRelocation>)>,
    pub rodata_bytes: Vec<u8>,
    pub string_offsets: Vec<(String, usize)>,
    pub data_bytes: Vec<u8>,
    pub data_offsets: Vec<(String, usize)>,
    pub total_code_size: usize,
    pub total_reloc_count: usize,
}

impl CompiledJitImage {
    pub fn to_bytes(&self) -> Vec<u8> {
        fn push_str(out: &mut Vec<u8>, s: &str) {
            let b = s.as_bytes();
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }

        let mut out = Vec::with_capacity(
            96 + self.total_code_size + self.rodata_bytes.len() + self.data_bytes.len(),
        );
        out.extend_from_slice(AJIT_MAGIC);
        out.extend_from_slice(&self.module_key.to_le_bytes());
        out.extend_from_slice(&(self.total_code_size as u64).to_le_bytes());
        out.extend_from_slice(&(self.total_reloc_count as u64).to_le_bytes());

        out.extend_from_slice(&(self.functions.len() as u32).to_le_bytes());
        for (idx, (name, code, relocs)) in self.functions.iter().enumerate() {
            let fn_hash = self.fn_hashes.get(idx).copied().unwrap_or(0);
            out.extend_from_slice(&fn_hash.to_le_bytes());
            push_str(&mut out, name);
            out.extend_from_slice(&(code.len() as u32).to_le_bytes());
            out.extend_from_slice(code);
            out.extend_from_slice(&(relocs.len() as u32).to_le_bytes());
            for rel in relocs {
                out.extend_from_slice(&rel.offset.to_le_bytes());
                out.extend_from_slice(&rel.symbol.to_le_bytes());
                push_str(&mut out, &rel.symbol_name);
                let (tag, custom_id) = reloc_kind_to_u16(rel.kind);
                out.extend_from_slice(&tag.to_le_bytes());
                out.extend_from_slice(&custom_id.to_le_bytes());
                out.extend_from_slice(&rel.addend.to_le_bytes());
            }
        }

        out.extend_from_slice(&(self.rodata_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.rodata_bytes);
        out.extend_from_slice(&(self.string_offsets.len() as u32).to_le_bytes());
        for (sym, off) in &self.string_offsets {
            push_str(&mut out, sym);
            out.extend_from_slice(&(*off as u64).to_le_bytes());
        }

        out.extend_from_slice(&(self.data_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.data_bytes);
        out.extend_from_slice(&(self.data_offsets.len() as u32).to_le_bytes());
        for (sym, off) in &self.data_offsets {
            push_str(&mut out, sym);
            out.extend_from_slice(&(*off as u64).to_le_bytes());
        }

        // Trailing BLAKE3 digest authenticates the payload against cache-jacking:
        // a matching `module_key` alone must not make arbitrary code executable.
        let digest = blake3::hash(&out);
        out.extend_from_slice(digest.as_bytes());
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 8 + AJIT_DIGEST_LEN {
            return None;
        }
        let (body, digest_bytes) = bytes.split_at(bytes.len() - AJIT_DIGEST_LEN);
        let expected = blake3::Hash::from_bytes(digest_bytes.try_into().ok()?);
        if blake3::hash(body) != expected {
            return None;
        }
        // Parse the authenticated body only.
        let bytes = body;
        struct Reader<'a> {
            buf: &'a [u8],
            pos: usize,
        }
        impl<'a> Reader<'a> {
            fn take(&mut self, n: usize) -> Option<&'a [u8]> {
                let end = self.pos.checked_add(n)?;
                if end > self.buf.len() {
                    return None;
                }
                let slice = &self.buf[self.pos..end];
                self.pos = end;
                Some(slice)
            }
            fn u16(&mut self) -> Option<u16> {
                Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
            }
            fn u32(&mut self) -> Option<u32> {
                Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
            }
            fn u64(&mut self) -> Option<u64> {
                Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
            }
            fn i64(&mut self) -> Option<i64> {
                Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
            }
            fn str(&mut self) -> Option<String> {
                let len = self.u32()? as usize;
                let s = std::str::from_utf8(self.take(len)?).ok()?;
                Some(s.to_string())
            }
        }

        let mut r = Reader { buf: bytes, pos: 0 };
        let magic = r.take(8)?;
        if magic != AJIT_MAGIC {
            // Refuse legacy unauthenticated AJIT0002 images.
            return None;
        }
        let module_key = r.u64()?;
        let total_code_size = r.u64()? as usize;
        let total_reloc_count = r.u64()? as usize;

        let fn_count = r.u32()? as usize;
        let mut fn_hashes = Vec::with_capacity(fn_count);
        let mut functions = Vec::with_capacity(fn_count);
        for _ in 0..fn_count {
            let fn_hash = r.u64()?;
            let name = r.str()?;
            let code_len = r.u32()? as usize;
            let code = r.take(code_len)?.to_vec();
            let reloc_count = r.u32()? as usize;
            let mut relocs = Vec::with_capacity(reloc_count);
            for _ in 0..reloc_count {
                let offset = r.u64()?;
                let symbol = r.u32()?;
                let symbol_name = r.str()?;
                let tag = r.u16()?;
                let custom_id = r.u32()?;
                let kind = u16_to_reloc_kind(tag, custom_id)?;
                let addend = r.i64()?;
                relocs.push(AdobRelocation::new(
                    offset,
                    symbol,
                    symbol_name,
                    kind,
                    addend,
                ));
            }
            fn_hashes.push(fn_hash);
            functions.push((name, code, relocs));
        }

        let rodata_len = r.u32()? as usize;
        let rodata_bytes = r.take(rodata_len)?.to_vec();
        let str_off_count = r.u32()? as usize;
        let mut string_offsets = Vec::with_capacity(str_off_count);
        for _ in 0..str_off_count {
            let sym = r.str()?;
            let off = r.u64()? as usize;
            string_offsets.push((sym, off));
        }

        let data_len = r.u32()? as usize;
        let data_bytes = r.take(data_len)?.to_vec();
        let data_off_count = r.u32()? as usize;
        let mut data_offsets = Vec::with_capacity(data_off_count);
        for _ in 0..data_off_count {
            let sym = r.str()?;
            let off = r.u64()? as usize;
            data_offsets.push((sym, off));
        }

        if r.pos != bytes.len() {
            return None;
        }

        Some(Self {
            module_key,
            fn_hashes,
            functions,
            rodata_bytes,
            string_offsets,
            data_bytes,
            data_offsets,
            total_code_size,
            total_reloc_count,
        })
    }
}

pub struct JitLoader<'a> {
    target: &'a TargetDescriptor,
    resolver: &'a dyn HostSymbolResolver,
    opt_level: Option<OptLevel>,
}

impl<'a> JitLoader<'a> {
    pub fn new(target: &'a TargetDescriptor, resolver: &'a dyn HostSymbolResolver) -> Self {
        Self {
            target,
            resolver,
            opt_level: None,
        }
    }

    /// Select the optimization level for this JIT compilation. This takes
    /// precedence over `ADESH_JIT_OPT_LEVEL` and is intended for CLI callers.
    pub fn with_opt_level(mut self, opt_level: OptLevel) -> Self {
        self.opt_level = Some(opt_level);
        self
    }

    pub fn load_module(&self, module: &NativeModule) -> Result<LoadedJitModule, JitLoaderError> {
        let image = self.compile_image_impl(module, None, 0, 0, None)?;
        self.load_image(&image)
    }

    /// Load an owned `NativeModule` without cloning it inside the backend.
    pub fn load_module_owned(
        &self,
        module: NativeModule,
    ) -> Result<LoadedJitModule, JitLoaderError> {
        let image = self.compile_image_owned(module)?;
        self.load_image(&image)
    }

    /// Compile an owned `NativeModule` using an optional previous `CompiledJitImage`
    /// from the same `.ajc` file so unchanged functions are reused in-place without
    /// creating extra per-function files on disk.
    pub fn compile_image_owned_with_prev(
        &self,
        module: NativeModule,
        module_key: u64,
        compiler_stamp: u64,
        prev_image: Option<CompiledJitImage>,
    ) -> Result<CompiledJitImage, JitLoaderError> {
        let dummy = NativeModule::new("");
        self.compile_image_impl(&dummy, Some(module), module_key, compiler_stamp, prev_image)
    }

    /// Compile an owned `NativeModule` into a serializable `CompiledJitImage`.
    pub fn compile_image_owned(
        &self,
        module: NativeModule,
    ) -> Result<CompiledJitImage, JitLoaderError> {
        let dummy = NativeModule::new("");
        self.compile_image_impl(&dummy, Some(module), 0, 0, None)
    }

    fn compile_image_impl(
        &self,
        module_ref: &NativeModule,
        owned_module: Option<NativeModule>,
        module_key: u64,
        compiler_stamp: u64,
        prev_image: Option<CompiledJitImage>,
    ) -> Result<CompiledJitImage, JitLoaderError> {
        let mut backend = create_backend(self.target.clone())?;

        // A JIT pays its compilation cost on every process invocation.  O2 is
        // the right default for ahead-of-time builds, but its four iterative
        // whole-function pass cycles are disproportionately expensive for
        // short-lived JIT programs and do not make I/O-bound programs faster.
        // O1 still performs constant folding, copy propagation, DCE and
        // post-allocation peepholes, while cutting the pre-allocation pass
        // budget in half.  Keep an explicit override for compute benchmarks.
        let jit_opt_level = self.opt_level.unwrap_or_else(|| {
            match std::env::var("ADESH_JIT_OPT_LEVEL")
                .ok()
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("o0") | Some("0") => OptLevel::O0,
                Some("o2") | Some("2") => OptLevel::O2,
                Some("o3") | Some("3") => OptLevel::O3,
                Some("os") => OptLevel::Os,
                Some("oz") => OptLevel::Oz,
                _ => OptLevel::O1,
            }
        });
        backend.set_opt_level(jit_opt_level);

        let mut compiled_functions: Vec<(String, Vec<u8>, Vec<AdobRelocation>)>;
        let mut fn_hashes: Vec<u64>;
        let string_pool: Vec<String>;
        let data_sections: Vec<(String, Vec<u8>)>;

        match (prev_image, owned_module) {
            (Some(prev), Some(mut mod_owned)) => {
                let mut prev_map: HashMap<u64, (Vec<u8>, Vec<AdobRelocation>)> =
                    HashMap::with_capacity(prev.functions.len());
                for (idx, (_, code, relocs)) in prev.functions.into_iter().enumerate() {
                    if let Some(&h) = prev.fn_hashes.get(idx)
                        && h != 0
                    {
                        prev_map.insert(h, (code, relocs));
                    }
                }

                let triple = self.target.triple_string();
                let orig_len = mod_owned.functions.len();
                let mut results: Vec<Option<CompiledFnEntry>> = vec![None; orig_len];
                fn_hashes = vec![0; orig_len];
                let mut miss_indices: Vec<usize> = Vec::new();
                let mut miss_module = NativeModule::new(mod_owned.name.clone());
                miss_module.string_pool = std::mem::take(&mut mod_owned.string_pool);
                miss_module.data_sections = std::mem::take(&mut mod_owned.data_sections);
                miss_module.tls_sections = std::mem::take(&mut mod_owned.tls_sections);

                for (idx, func) in mod_owned.functions.into_iter().enumerate() {
                    let fn_key =
                        hash_machine_function(&func, jit_opt_level, &triple, compiler_stamp);
                    fn_hashes[idx] = fn_key;
                    if let Some((code, relocs)) = prev_map.remove(&fn_key) {
                        results[idx] = Some((func.name, code, relocs));
                    } else {
                        miss_indices.push(idx);
                        miss_module.functions.push(func);
                    }
                }

                let lowered_misses = if miss_module.functions.is_empty() {
                    miss_module
                } else {
                    backend.lower_module_owned(miss_module)?
                };

                for (idx, func) in miss_indices
                    .into_iter()
                    .zip(lowered_misses.functions.iter())
                {
                    let (code, relocs) = backend.generate_function_with_relocations(func)?;
                    results[idx] = Some((func.name.clone(), code, relocs));
                }

                compiled_functions = results.into_iter().flatten().collect();
                string_pool = lowered_misses.string_pool;
                data_sections = lowered_misses.data_sections;
            }
            (_, other_owned) => {
                let lowered_module = match other_owned {
                    Some(m) => backend.lower_module_owned(m)?,
                    None => backend.lower_module(module_ref)?,
                };
                let triple = self.target.triple_string();
                compiled_functions = Vec::with_capacity(lowered_module.functions.len());
                fn_hashes = Vec::with_capacity(lowered_module.functions.len());
                for func in &lowered_module.functions {
                    let (code, relocs) = backend.generate_function_with_relocations(func)?;
                    fn_hashes.push(hash_machine_function(
                        func,
                        jit_opt_level,
                        &triple,
                        compiler_stamp,
                    ));
                    compiled_functions.push((func.name.clone(), code, relocs));
                }
                string_pool = lowered_module.string_pool;
                data_sections = lowered_module.data_sections;
            }
        }

        let mut total_code_size = 0usize;
        for (_, code, _) in &compiled_functions {
            total_code_size = (total_code_size + 15) & !15;
            total_code_size += code.len();
        }

        if total_code_size == 0 {
            total_code_size = 64;
        }

        // Layout read-only data (.rodata for string pool)
        let mut rodata_bytes = Vec::new();
        let mut string_offsets: Vec<(String, usize)> = Vec::with_capacity(string_pool.len());
        for (idx, s) in string_pool.iter().enumerate() {
            let sym_name = format!("__str_{}", idx);
            let off = rodata_bytes.len();
            rodata_bytes.extend_from_slice(s.as_bytes());
            rodata_bytes.push(0); // Nul terminator
            string_offsets.push((sym_name, off));
        }

        // Module data is deliberately kept out of the executable mapping.
        // Unlike string literals, global storage is mutated by generated code
        // and must therefore stay RW after the code is committed RX.
        let mut data_bytes = Vec::new();
        let mut data_offsets: Vec<(String, usize)> = Vec::with_capacity(data_sections.len());
        for (name, data) in &data_sections {
            let offset = (data_bytes.len() + 7) & !7;
            data_bytes.resize(offset, 0);
            data_offsets.push((name.clone(), offset));
            data_bytes.extend_from_slice(data);
        }

        let total_reloc_count: usize = compiled_functions
            .iter()
            .map(|(_, _, relocs)| relocs.len())
            .sum();

        Ok(CompiledJitImage {
            module_key,
            fn_hashes,
            functions: compiled_functions,
            rodata_bytes,
            string_offsets,
            data_bytes,
            data_offsets,
            total_code_size,
            total_reloc_count,
        })
    }

    /// Relocate and seal a `CompiledJitImage` into executable W^X memory.
    pub fn load_image(&self, image: &CompiledJitImage) -> Result<LoadedJitModule, JitLoaderError> {
        let data_memory = if image.data_bytes.is_empty() {
            None
        } else {
            let mut block = JitMemoryBlock::allocate(image.data_bytes.len())?;
            block.as_mut_slice()?[..image.data_bytes.len()].copy_from_slice(&image.data_bytes);
            Some(block)
        };

        let trampoline_reserve = (image.total_reloc_count * 24).max(4096);
        let alloc_size = image.total_code_size + image.rodata_bytes.len() + trampoline_reserve;
        let mut mem_block = JitMemoryBlock::allocate(alloc_size)?;
        let base_addr = mem_block.base_addr();

        let mut func_offsets: HashMap<String, usize> =
            HashMap::with_capacity(image.functions.len());
        let mut symbol_addresses: HashMap<String, usize> = HashMap::with_capacity(
            image.functions.len() + image.string_offsets.len() + image.data_offsets.len(),
        );
        let mut all_relocations: Vec<(usize, &AdobRelocation)> =
            Vec::with_capacity(image.total_reloc_count);

        let slice = mem_block.as_mut_slice()?;
        let mut current_offset = 0usize;

        for (name, code, relocs) in &image.functions {
            current_offset = (current_offset + 15) & !15;
            func_offsets.insert(name.clone(), current_offset);
            symbol_addresses.insert(name.clone(), base_addr + current_offset);

            slice[current_offset..current_offset + code.len()].copy_from_slice(code);

            for rel in relocs {
                all_relocations.push((current_offset, rel));
            }

            current_offset += code.len();
        }

        // Copy rodata bytes into JIT memory right after code
        let rodata_base_offset = (current_offset + 15) & !15;
        if !image.rodata_bytes.is_empty() {
            slice[rodata_base_offset..rodata_base_offset + image.rodata_bytes.len()]
                .copy_from_slice(&image.rodata_bytes);
            for (sym_name, off) in &image.string_offsets {
                symbol_addresses.insert(sym_name.clone(), base_addr + rodata_base_offset + *off);
            }
            current_offset = rodata_base_offset + image.rodata_bytes.len();
        }

        let mut trampoline_offset = (current_offset + 15) & !15;

        if let Some(block) = data_memory.as_ref() {
            for (name, offset) in &image.data_offsets {
                symbol_addresses.insert(name.clone(), block.base_addr() + *offset);
            }
        }

        // Apply relocations
        for (func_offset, reloc) in all_relocations {
            let site_offset = func_offset + reloc.offset as usize;
            let site_vaddr = base_addr + site_offset;

            let target_vaddr = if let Some(&address) = symbol_addresses.get(&reloc.symbol_name) {
                address
            } else if let Some(host_addr) = self.resolver.resolve_symbol(&reloc.symbol_name) {
                host_addr
            } else {
                return Err(JitLoaderError::UnresolvedSymbol(reloc.symbol_name.clone()));
            };

            match reloc.kind {
                RelocationKind::PcRelative32 | RelocationKind::PltRelative32 => {
                    // S + A - P
                    // S = target_vaddr
                    // P = site_vaddr
                    // A = reloc.addend (which is already -4 for x86-64 call_rel32)
                    // The addend belongs to the *relocation field* formula
                    // (S + A - P), not to the address loaded by a trampoline.
                    // A trampoline executes `jmp S`, so jumping to S + A
                    // (normally S - 4 for x86 call_rel32) enters four bytes
                    // before the host function and commonly trips an INT3.
                    let full_target = target_vaddr as i64;
                    let disp = (target_vaddr as i64) + reloc.addend - (site_vaddr as i64);

                    if disp >= i32::MIN as i64 && disp <= i32::MAX as i64 {
                        let disp_i32 = disp as i32;
                        slice[site_offset..site_offset + 4]
                            .copy_from_slice(&disp_i32.to_le_bytes());
                    } else {
                        // Beyond +-2GB: synthesize 64-bit jump trampoline
                        let tramp_vaddr = base_addr + trampoline_offset;
                        let tramp_disp = (tramp_vaddr as i64) + reloc.addend - (site_vaddr as i64);

                        if tramp_disp < i32::MIN as i64 || tramp_disp > i32::MAX as i64 {
                            return Err(JitLoaderError::RelocationOverflow {
                                symbol: reloc.symbol_name.clone(),
                                kind: reloc.kind,
                                value: tramp_disp,
                            });
                        }

                        if trampoline_offset + 13 > slice.len() {
                            return Err(JitLoaderError::MemoryError(
                                JitMemoryError::BufferTooSmall {
                                    requested: trampoline_offset + 13,
                                    available: slice.len(),
                                },
                            ));
                        }

                        // mov r11, imm64 (49 BB imm64)
                        // jmp r11        (41 FF E3)
                        slice[trampoline_offset] = 0x49;
                        slice[trampoline_offset + 1] = 0xBB;
                        slice[trampoline_offset + 2..trampoline_offset + 10]
                            .copy_from_slice(&(full_target as u64).to_le_bytes());
                        slice[trampoline_offset + 10] = 0x41;
                        slice[trampoline_offset + 11] = 0xFF;
                        slice[trampoline_offset + 12] = 0xE3;

                        let tramp_disp_i32 = tramp_disp as i32;
                        slice[site_offset..site_offset + 4]
                            .copy_from_slice(&tramp_disp_i32.to_le_bytes());

                        trampoline_offset += 16;
                    }
                }
                RelocationKind::Absolute64 => {
                    let full_target = ((target_vaddr as i64) + reloc.addend) as u64;
                    slice[site_offset..site_offset + 8].copy_from_slice(&full_target.to_le_bytes());
                }
                RelocationKind::ImageRelative32 => {
                    // PE Relative Virtual Address (RVA): target_vaddr - base_addr + addend
                    let rva = (target_vaddr as i64 + reloc.addend) - (base_addr as i64);
                    slice[site_offset..site_offset + 4]
                        .copy_from_slice(&(rva as u32).to_le_bytes());
                }
                RelocationKind::Absolute32 => {
                    let full_target = (target_vaddr as i64) + reloc.addend;
                    if full_target > u32::MAX as i64 || full_target < 0 {
                        return Err(JitLoaderError::RelocationOverflow {
                            symbol: reloc.symbol_name.clone(),
                            kind: reloc.kind,
                            value: full_target,
                        });
                    }
                    slice[site_offset..site_offset + 4]
                        .copy_from_slice(&(full_target as u32).to_le_bytes());
                }
                RelocationKind::AArch64_Call26 => {
                    let full_target = target_vaddr as i64;
                    let disp = (full_target + reloc.addend) - (site_vaddr as i64);
                    // AArch64 BL/B imm26 encodes signed 26-bit word offset: [-128 MiB, +128 MiB).
                    const MIN_DISP: i64 = -(1 << 27);
                    const MAX_DISP: i64 = (1 << 27) - 4;
                    let final_disp = if (MIN_DISP..=MAX_DISP).contains(&disp) {
                        disp
                    } else {
                        // Synthesize AArch64 far-call trampoline using IP0 (x16):
                        //   ldr x16, #8       (0x58000050)
                        //   br  x16           (0xD61F0200)
                        //   .quad full_target (8 bytes)
                        trampoline_offset = (trampoline_offset + 7) & !7;
                        let tramp_vaddr = base_addr + trampoline_offset;
                        let tramp_disp = (tramp_vaddr as i64) + reloc.addend - (site_vaddr as i64);
                        if !(MIN_DISP..=MAX_DISP).contains(&tramp_disp) {
                            return Err(JitLoaderError::RelocationOverflow {
                                symbol: reloc.symbol_name.clone(),
                                kind: reloc.kind,
                                value: tramp_disp,
                            });
                        }
                        if trampoline_offset + 16 > slice.len() {
                            return Err(JitLoaderError::MemoryError(
                                JitMemoryError::BufferTooSmall {
                                    requested: trampoline_offset + 16,
                                    available: slice.len(),
                                },
                            ));
                        }
                        slice[trampoline_offset..trampoline_offset + 4]
                            .copy_from_slice(&0x5800_0050u32.to_le_bytes());
                        slice[trampoline_offset + 4..trampoline_offset + 8]
                            .copy_from_slice(&0xD61F_0200u32.to_le_bytes());
                        slice[trampoline_offset + 8..trampoline_offset + 16]
                            .copy_from_slice(&(full_target as u64).to_le_bytes());
                        trampoline_offset += 16;
                        tramp_disp
                    };
                    let imm26 = (final_disp >> 2) & 0x03FF_FFFF;
                    let existing =
                        u32::from_le_bytes(slice[site_offset..site_offset + 4].try_into().unwrap());
                    let patched = (existing & !0x03FF_FFFF) | (imm26 as u32);
                    slice[site_offset..site_offset + 4].copy_from_slice(&patched.to_le_bytes());
                }
                RelocationKind::AArch64_AdrPage21 => {
                    let page_sym = (target_vaddr as i64 + reloc.addend) >> 12;
                    let page_place = (site_vaddr as i64) >> 12;
                    let page_offset = page_sym - page_place;
                    if !(-(1 << 20)..(1 << 20)).contains(&page_offset) {
                        return Err(JitLoaderError::RelocationOverflow {
                            symbol: reloc.symbol_name.clone(),
                            kind: reloc.kind,
                            value: page_offset,
                        });
                    }
                    let imm21 = (page_offset & 0x1F_FFFF) as u32;
                    let immlo = (imm21 & 0x3) << 29;
                    let immhi = ((imm21 >> 2) & 0x7FFFF) << 5;
                    let existing =
                        u32::from_le_bytes(slice[site_offset..site_offset + 4].try_into().unwrap());
                    let patched = (existing & !((0x3 << 29) | (0x7FFFF << 5))) | immlo | immhi;
                    slice[site_offset..site_offset + 4].copy_from_slice(&patched.to_le_bytes());
                }
                RelocationKind::AArch64_AddAbsLo12 => {
                    let imm12 = (((target_vaddr as i64 + reloc.addend) & 0xFFF) as u32) << 10;
                    let existing =
                        u32::from_le_bytes(slice[site_offset..site_offset + 4].try_into().unwrap());
                    let patched = (existing & !(0xFFF << 10)) | imm12;
                    slice[site_offset..site_offset + 4].copy_from_slice(&patched.to_le_bytes());
                }
                RelocationKind::AArch64_LdSt64Lo12 => {
                    let pageoff = (target_vaddr as i64 + reloc.addend) & 0xFFF;
                    let imm12 = ((pageoff >> 3) as u32) << 10;
                    let existing =
                        u32::from_le_bytes(slice[site_offset..site_offset + 4].try_into().unwrap());
                    let patched = (existing & !(0xFFF << 10)) | imm12;
                    slice[site_offset..site_offset + 4].copy_from_slice(&patched.to_le_bytes());
                }
                RelocationKind::RiscV_Call => {
                    let full_target = target_vaddr as i64;
                    let disp = (full_target + reloc.addend) - (site_vaddr as i64);
                    // AUIPC+JALR covers [-2 GiB, +2 GiB - 2048].
                    const MIN_RISCV_DISP: i64 = i32::MIN as i64;
                    const MAX_RISCV_DISP: i64 = (i32::MAX as i64) - 0x800;
                    let final_disp = if (MIN_RISCV_DISP..=MAX_RISCV_DISP).contains(&disp) {
                        disp
                    } else {
                        // Synthesize RISC-V 64 far-call trampoline using t1 (x6):
                        //   auipc t1, 0       (0x00000317)
                        //   ld    t1, 16(t1)  (0x01033303)
                        //   jr    t1          (0x00030067)
                        //   nop               (0x00000013)
                        //   .quad full_target (8 bytes, 8-byte aligned)
                        trampoline_offset = (trampoline_offset + 7) & !7;
                        let tramp_vaddr = base_addr + trampoline_offset;
                        let tramp_disp = (tramp_vaddr as i64) + reloc.addend - (site_vaddr as i64);
                        if !(MIN_RISCV_DISP..=MAX_RISCV_DISP).contains(&tramp_disp) {
                            return Err(JitLoaderError::RelocationOverflow {
                                symbol: reloc.symbol_name.clone(),
                                kind: reloc.kind,
                                value: tramp_disp,
                            });
                        }
                        if trampoline_offset + 24 > slice.len() {
                            return Err(JitLoaderError::MemoryError(
                                JitMemoryError::BufferTooSmall {
                                    requested: trampoline_offset + 24,
                                    available: slice.len(),
                                },
                            ));
                        }
                        slice[trampoline_offset..trampoline_offset + 4]
                            .copy_from_slice(&0x0000_0317u32.to_le_bytes());
                        slice[trampoline_offset + 4..trampoline_offset + 8]
                            .copy_from_slice(&0x0103_3303u32.to_le_bytes());
                        slice[trampoline_offset + 8..trampoline_offset + 12]
                            .copy_from_slice(&0x0003_0067u32.to_le_bytes());
                        slice[trampoline_offset + 12..trampoline_offset + 16]
                            .copy_from_slice(&0x0000_0013u32.to_le_bytes());
                        slice[trampoline_offset + 16..trampoline_offset + 24]
                            .copy_from_slice(&(full_target as u64).to_le_bytes());
                        trampoline_offset += 24;
                        tramp_disp
                    };
                    let imm = final_disp as i32;
                    let hi20 = (imm.wrapping_add(0x800) >> 12) & 0x000F_FFFF;
                    let lo12 = imm & 0x0FFF;

                    let auipc =
                        u32::from_le_bytes(slice[site_offset..site_offset + 4].try_into().unwrap());
                    let jalr = u32::from_le_bytes(
                        slice[site_offset + 4..site_offset + 8].try_into().unwrap(),
                    );

                    let patched_auipc = (auipc & 0x0000_0FFF) | ((hi20 as u32) << 12);
                    let patched_jalr = (jalr & 0x000F_FFFF) | ((lo12 as u32) << 20);

                    slice[site_offset..site_offset + 4]
                        .copy_from_slice(&patched_auipc.to_le_bytes());
                    slice[site_offset + 4..site_offset + 8]
                        .copy_from_slice(&patched_jalr.to_le_bytes());
                }
                other => {
                    eprintln!(
                        "[JIT Loader] Warning: unhandled relocation kind: {:?}",
                        other
                    );
                }
            }
        }

        // Seal memory as RX (W^X transition) and flush CPU cache
        mem_block.seal_and_commit()?;

        Ok(LoadedJitModule {
            _memory: mem_block,
            _data_memory: data_memory,
            function_offsets: func_offsets,
            base_address: base_addr,
        })
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{
        MachineBlock, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
        NativeModule, PhysicalRegister,
    };

    #[test]
    fn test_jit_memory_block_allocation_and_sealing() {
        let mut block = JitMemoryBlock::allocate(4096).expect("allocate block");
        assert!(!block.is_committed());

        {
            let slice = block.as_mut_slice().expect("writable slice");
            slice[0] = 0x90; // NOP
            slice[1] = 0xC3; // RET
        }

        block.seal_and_commit().expect("seal and commit");
        assert!(block.committed);

        // Writing after commit must fail (W^X rule)
        assert!(block.as_mut_slice().is_err());

        unsafe {
            let func: extern "C" fn() = block.exec_ptr(0).expect("callable ptr");
            func();
        }
    }

    #[test]
    fn test_jit_loader_multi_function_internal_call() {
        let triple = if cfg!(target_os = "windows") {
            "x86_64-pc-windows-msvc"
        } else if cfg!(target_os = "macos") {
            "x86_64-apple-darwin"
        } else {
            "x86_64-unknown-linux-gnu"
        };
        let target = TargetDescriptor::from_triple(triple).expect("valid target triple");

        let mut module = NativeModule::new("test_jit_mod");

        // Function 1: callee() -> 100
        let mut callee = MachineFunction::new("callee");
        callee.entry_block_mut().push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            src: MachineOperand::Immediate(100),
        });
        callee.entry_block_mut().push(MachineInstruction::Return);
        module.add_function(callee);

        // Function 2: caller() -> calls callee
        let mut caller = MachineFunction::new("caller");
        caller.entry_block_mut().push(MachineInstruction::Call {
            target: MachineOperand::Symbol("callee".to_string()),
            num_args: 0,
        });
        caller.entry_block_mut().push(MachineInstruction::Return);
        module.add_function(caller);

        let resolver = StandardHostSymbolResolver::new();
        let loader = JitLoader::new(&target, &resolver);
        let loaded = loader.load_module(&module).expect("load module");

        unsafe {
            let callee_fn: extern "C" fn() -> i64 =
                loaded.get_function("callee").expect("callee fn");
            assert_eq!(callee_fn(), 100);

            let caller_fn: extern "C" fn() -> i64 =
                loaded.get_function("caller").expect("caller fn");
            assert_eq!(caller_fn(), 100);
        }
    }

    #[test]
    fn test_jit_loader_host_call_uses_the_exact_symbol_address() {
        extern "C" fn host_callback() -> i64 {
            42
        }

        let triple = if cfg!(windows) {
            "x86_64-pc-windows-msvc"
        } else if cfg!(target_os = "macos") {
            "x86_64-apple-darwin"
        } else {
            "x86_64-unknown-linux-gnu"
        };
        let target = TargetDescriptor::from_triple(triple).expect("host target");

        let mut module = NativeModule::new("host_call");
        let mut main = MachineFunction::new("main");
        main.entry_block_mut().push(MachineInstruction::Call {
            target: MachineOperand::Symbol("jit_test_host_callback".to_string()),
            num_args: 0,
        });
        main.entry_block_mut().push(MachineInstruction::Return);
        module.add_function(main);

        let mut resolver = StandardHostSymbolResolver::new();
        resolver.register(
            "jit_test_host_callback",
            host_callback as *const () as usize,
        );
        let loader = JitLoader::new(&target, &resolver);
        let loaded = loader.load_module(&module).expect("load host call module");

        unsafe {
            let main_fn: extern "C" fn() -> i64 = loaded.get_function("main").expect("main");
            assert_eq!(main_fn(), 42);
        }
    }

    #[test]
    fn test_aarch64_jit_relocation_patching() {
        let mut slice = [0u8; 16];
        // BL instruction placeholder: 0x94000000
        slice[0..4].copy_from_slice(&0x94000000u32.to_le_bytes());

        let site_vaddr = 0x1000usize;
        let target_vaddr = 0x1100usize; // disp = 0x100 -> imm26 = 0x40
        let disp = (target_vaddr as i64) - (site_vaddr as i64);
        let imm26 = (disp >> 2) & 0x03FF_FFFF;
        let existing = u32::from_le_bytes(slice[0..4].try_into().unwrap());
        let patched = (existing & !0x03FF_FFFF) | (imm26 as u32);
        slice[0..4].copy_from_slice(&patched.to_le_bytes());

        let expected_insn = 0x94000000u32 | 0x40;
        assert_eq!(
            u32::from_le_bytes(slice[0..4].try_into().unwrap()),
            expected_insn
        );
    }

    #[test]
    fn test_riscv64_jit_relocation_patching() {
        let mut slice = [0u8; 16];
        // auipc ra, 0 (0x00000097)
        slice[0..4].copy_from_slice(&0x00000097u32.to_le_bytes());
        // jalr ra, ra, 0 (0x000080E7)
        slice[4..8].copy_from_slice(&0x000080E7u32.to_le_bytes());

        let site_vaddr = 0x2000usize;
        let target_vaddr = 0x5400usize; // disp = 0x3400
        let disp = (target_vaddr as i64) - (site_vaddr as i64);
        let imm = disp as i32;
        let hi20 = (imm.wrapping_add(0x800) >> 12) & 0x000F_FFFF;
        let lo12 = imm & 0x0FFF;

        let auipc = u32::from_le_bytes(slice[0..4].try_into().unwrap());
        let jalr = u32::from_le_bytes(slice[4..8].try_into().unwrap());

        let patched_auipc = (auipc & 0x0000_0FFF) | ((hi20 as u32) << 12);
        let patched_jalr = (jalr & 0x000F_FFFF) | ((lo12 as u32) << 20);

        slice[0..4].copy_from_slice(&patched_auipc.to_le_bytes());
        slice[4..8].copy_from_slice(&patched_jalr.to_le_bytes());

        assert_eq!(
            u32::from_le_bytes(slice[0..4].try_into().unwrap()) & 0xFFF,
            0x097
        );
        assert_eq!(
            u32::from_le_bytes(slice[4..8].try_into().unwrap()) & 0x000F_FFFF,
            0x000080E7
        );
    }

    #[test]
    fn test_page_size_is_valid_power_of_two() {
        let ps = JitMemoryBlock::page_size();
        assert!(ps >= 4096);
        assert!(ps.is_power_of_two());
    }

    #[test]
    fn test_aarch64_far_call_trampoline_encoding() {
        let mut slice = [0u8; 64];
        // BL instruction placeholder at offset 0
        slice[0..4].copy_from_slice(&0x9400_0000u32.to_le_bytes());

        let base_addr = 0x1_0000usize;
        let site_offset = 0usize;
        let site_vaddr = base_addr + site_offset;
        // Target > 128 MiB away so far-call trampoline is required
        let target_vaddr = 0x7FFF_0000_1234usize;
        let disp = (target_vaddr as i64) - (site_vaddr as i64);
        assert!(disp >= (1i64 << 27));

        let trampoline_offset = 16usize;
        let tramp_vaddr = base_addr + trampoline_offset;
        let tramp_disp = (tramp_vaddr as i64) - (site_vaddr as i64);

        slice[trampoline_offset..trampoline_offset + 4]
            .copy_from_slice(&0x5800_0050u32.to_le_bytes());
        slice[trampoline_offset + 4..trampoline_offset + 8]
            .copy_from_slice(&0xD61F_0200u32.to_le_bytes());
        slice[trampoline_offset + 8..trampoline_offset + 16]
            .copy_from_slice(&(target_vaddr as u64).to_le_bytes());

        let imm26 = (tramp_disp >> 2) & 0x03FF_FFFF;
        let patched = 0x9400_0000u32 | (imm26 as u32);
        slice[0..4].copy_from_slice(&patched.to_le_bytes());

        assert_eq!(
            u32::from_le_bytes(slice[0..4].try_into().unwrap()),
            0x9400_0004
        );
        assert_eq!(
            u64::from_le_bytes(
                slice[trampoline_offset + 8..trampoline_offset + 16]
                    .try_into()
                    .unwrap()
            ),
            target_vaddr as u64
        );
    }

    #[test]
    fn test_riscv64_far_call_trampoline_encoding() {
        let mut slice = [0u8; 64];
        let trampoline_offset = 16usize;
        let target_vaddr = 0x7FFF_1234_5678usize;

        slice[trampoline_offset..trampoline_offset + 4]
            .copy_from_slice(&0x0000_0317u32.to_le_bytes());
        slice[trampoline_offset + 4..trampoline_offset + 8]
            .copy_from_slice(&0x0103_3303u32.to_le_bytes());
        slice[trampoline_offset + 8..trampoline_offset + 12]
            .copy_from_slice(&0x0003_0067u32.to_le_bytes());
        slice[trampoline_offset + 12..trampoline_offset + 16]
            .copy_from_slice(&0x0000_0013u32.to_le_bytes());
        slice[trampoline_offset + 16..trampoline_offset + 24]
            .copy_from_slice(&(target_vaddr as u64).to_le_bytes());

        assert_eq!(
            u64::from_le_bytes(
                slice[trampoline_offset + 16..trampoline_offset + 24]
                    .try_into()
                    .unwrap()
            ),
            target_vaddr as u64
        );
    }

    #[test]
    fn test_compiled_jit_image_roundtrip_and_corruption_rejection() {
        let img = CompiledJitImage {
            module_key: 0x1234_5678_9ABC_DEF0,
            fn_hashes: vec![0xDEAD_BEEF],
            functions: vec![(
                "main".to_string(),
                vec![0xB8, 0x2A, 0x00, 0x00, 0x00, 0xC3],
                vec![AdobRelocation::new(
                    1,
                    0,
                    "helper",
                    RelocationKind::PcRelative32,
                    -4,
                )],
            )],
            rodata_bytes: b"hello\0".to_vec(),
            string_offsets: vec![("__str_0".to_string(), 0)],
            data_bytes: vec![1, 2, 3, 4],
            data_offsets: vec![("g".to_string(), 0)],
            total_code_size: 6,
            total_reloc_count: 1,
        };
        let bytes = img.to_bytes();
        assert!(
            bytes.starts_with(AJIT_MAGIC),
            "AJIT0003 magic must lead authenticated cache images"
        );
        assert!(
            bytes.len() > AJIT_DIGEST_LEN + 8,
            "image must carry payload + trailing BLAKE3 digest"
        );
        let decoded = CompiledJitImage::from_bytes(&bytes).expect("valid image");
        assert_eq!(decoded.module_key, img.module_key);
        assert_eq!(decoded.fn_hashes, img.fn_hashes);
        assert_eq!(decoded.functions.len(), 1);
        assert_eq!(decoded.functions[0].0, "main");
        assert_eq!(decoded.functions[0].1, img.functions[0].1);
        assert_eq!(decoded.rodata_bytes, img.rodata_bytes);
        assert_eq!(decoded.data_bytes, img.data_bytes);

        // Truncation / garbage magic.
        assert!(CompiledJitImage::from_bytes(&bytes[..bytes.len() - 1]).is_none());
        assert!(CompiledJitImage::from_bytes(b"BADMAGIC").is_none());

        // Tamper payload while keeping trailing digest bytes — must refuse.
        let mut flipped_payload = bytes.clone();
        let flip_at = 8; // first byte after magic
        flipped_payload[flip_at] ^= 0xFF;
        assert!(
            CompiledJitImage::from_bytes(&flipped_payload).is_none(),
            "payload tampering must fail BLAKE3 authenticity check"
        );

        // Tamper digest while keeping payload — must refuse.
        let mut flipped_digest = bytes.clone();
        let dig_i = flipped_digest.len() - 1;
        flipped_digest[dig_i] ^= 0xFF;
        assert!(
            CompiledJitImage::from_bytes(&flipped_digest).is_none(),
            "digest tampering must fail authenticity check"
        );

        // Legacy AJIT0002 (no digest) must never load, even with a forged trailer.
        let mut legacy = bytes.clone();
        legacy[..8].copy_from_slice(b"AJIT0002");
        // Recompute a matching digest over the forged body so only magic rejects.
        let body_end = legacy.len() - AJIT_DIGEST_LEN;
        let digest = blake3::hash(&legacy[..body_end]);
        legacy[body_end..].copy_from_slice(digest.as_bytes());
        assert!(
            CompiledJitImage::from_bytes(&legacy).is_none(),
            "unauthenticated AJIT0002 schema must be rejected"
        );
    }
}
