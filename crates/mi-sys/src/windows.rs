//! Windows OS primitives (`VirtualAlloc2` / `VirtualAlloc` / `VirtualProtect` / QPC / BCrypt),
//! matching Microsoft `mimalloc` `src/prim/windows/prim.c`.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::{validate_alloc_params, OsAllocInfo, OsError, OsMemory, OsProtect};

const MEM_COMMIT: u32 = 0x0000_1000;
const MEM_RESERVE: u32 = 0x0000_2000;
const MEM_DECOMMIT: u32 = 0x0000_4000;
const MEM_RELEASE: u32 = 0x0000_8000;
const MEM_RESET: u32 = 0x0008_0000;
const MEM_LARGE_PAGES: u32 = 0x2000_0000;

const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READWRITE: u32 = 0x04;

const MEM_EXTENDED_PARAMETER_ADDRESS_REQUIREMENTS: u64 = 1;
const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

const WIN_ALLOC_GRANULARITY: usize = 65_536;
const OVERALIGNED_PROBE_ATTEMPTS: usize = 32;

static RETRY_ON_OOM_MS: AtomicU64 = AtomicU64::new(400);

#[repr(C)]
struct SystemInfo {
    _oem_id: u32,
    dw_page_size: u32,
    _min_app_addr: *mut c_void,
    _max_app_addr: *mut c_void,
    _active_processor_mask: usize,
    _number_of_processors: u32,
    _processor_type: u32,
    _allocation_granularity: u32,
    _processor_level: u16,
    _processor_revision: u16,
}

#[repr(C)]
struct MemAddressRequirements {
    lowest_starting_address: *mut c_void,
    highest_ending_address: *mut c_void,
    alignment: usize,
}

#[repr(C)]
struct MemExtendedParameter {
    type_and_reserved: u64,
    pointer: *mut c_void,
}

type VirtualAlloc2Fn = unsafe extern "system" fn(
    process: *mut c_void,
    base_address: *mut c_void,
    size: usize,
    allocation_type: u32,
    page_protection: u32,
    extended_parameters: *mut MemExtendedParameter,
    parameter_count: u32,
) -> *mut c_void;

type VirtualAllocExNumaFn = unsafe extern "system" fn(
    process: *mut c_void,
    lp_address: *mut c_void,
    dw_size: usize,
    fl_allocation_type: u32,
    fl_protect: u32,
    nnd_preferred: u32,
) -> *mut c_void;

type GetNumaHighestNodeNumberFn = unsafe extern "system" fn(highest: *mut u32) -> i32;

#[repr(C)]
struct ProcessorNumber {
    group: u16,
    number: u8,
    reserved: u8,
}

type GetCurrentProcessorNumberExFn = unsafe extern "system" fn(proc_num: *mut ProcessorNumber);
type GetNumaProcessorNodeExFn =
    unsafe extern "system" fn(proc_num: *const ProcessorNumber, node_num: *mut u16) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn GetSystemInfo(lp_system_info: *mut SystemInfo);
    fn GetCurrentProcess() -> *mut c_void;
    fn Sleep(dw_milliseconds: u32);
    fn VirtualAlloc(
        lp_address: *mut c_void,
        dw_size: usize,
        fl_allocation_type: u32,
        fl_protect: u32,
    ) -> *mut c_void;
    fn VirtualFree(lp_address: *mut c_void, dw_size: usize, dw_free_type: u32) -> i32;
    fn VirtualProtect(
        lp_address: *mut c_void,
        dw_size: usize,
        fl_new_protect: u32,
        lpfl_old_protect: *mut u32,
    ) -> i32;
    fn QueryPerformanceCounter(lp_performance_count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(lp_frequency: *mut i64) -> i32;
    fn GetCurrentThreadId() -> u32;
    fn GetLargePageMinimum() -> usize;
    fn GetModuleHandleA(lp_module_name: *const u8) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(
        h_algorithm: *mut c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> i32;
}

fn resolve_kernel32_sym(name: &core::ffi::CStr) -> *mut c_void {
    // SAFETY: NUL-terminated static ASCII module/symbol names for `kernel32.dll`.
    unsafe {
        let h_mod = GetModuleHandleA(c"kernel32.dll".as_ptr().cast());
        if h_mod.is_null() {
            return ptr::null_mut();
        }
        GetProcAddress(h_mod, name.as_ptr().cast())
    }
}

fn resolve_virtual_alloc2() -> Option<VirtualAlloc2Fn> {
    // SAFETY: NUL-terminated static ASCII module/symbol names for `kernelbase.dll!VirtualAlloc2`.
    let proc = unsafe {
        let h_mod = GetModuleHandleA(c"kernelbase.dll".as_ptr().cast());
        if h_mod.is_null() {
            return None;
        }
        GetProcAddress(h_mod, c"VirtualAlloc2".as_ptr().cast())
    };
    if proc.is_null() {
        None
    } else {
        // SAFETY: `VirtualAlloc2` in `kernelbase.dll` has the exact `VirtualAlloc2Fn` ABI.
        Some(unsafe { core::mem::transmute::<*mut c_void, VirtualAlloc2Fn>(proc) })
    }
}

unsafe fn virtual_alloc_with_retry(
    addr: *mut c_void,
    size: usize,
    alloc_flags: u32,
    prot: u32,
) -> *mut c_void {
    let budget = RETRY_ON_OOM_MS.load(Ordering::Relaxed);
    let mut waited = 0u64;
    loop {
        // SAFETY: Caller guarantees valid `VirtualAlloc` parameters.
        let raw = unsafe { VirtualAlloc(addr, size, alloc_flags, prot) };
        if !raw.is_null() || waited >= budget {
            return raw;
        }
        let step = (budget - waited).clamp(1, 10);
        // SAFETY: `Sleep` takes an integer duration in milliseconds.
        unsafe { Sleep(step as u32) };
        waited = waited.saturating_add(step);
    }
}

/// Windows OS primitive backend backed directly by `kernel32.dll` / `kernelbase.dll` / `bcrypt.dll`.
#[derive(Copy, Clone, Debug, Default)]
pub struct WindowsOsMemory;

impl WindowsOsMemory {
    /// Creates a new [`WindowsOsMemory`] handle.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl OsMemory for WindowsOsMemory {
    fn page_size(&self) -> usize {
        let mut info = MaybeUninit::<SystemInfo>::zeroed();
        // SAFETY: `info` is a valid writable `SystemInfo` buffer of exact size expected by `GetSystemInfo`.
        let raw_page = unsafe {
            GetSystemInfo(info.as_mut_ptr());
            info.assume_init().dw_page_size as usize
        };
        if raw_page == 0 || !raw_page.is_power_of_two() {
            4096
        } else {
            raw_page
        }
    }

    unsafe fn reserve_aligned(
        &self,
        size: usize,
        align: usize,
        commit: bool,
    ) -> Result<OsAllocInfo, OsError> {
        let page = self.page_size();
        let (aligned_size, aligned_align) = validate_alloc_params(size, align, page)?;
        let alloc_flags = if commit {
            MEM_RESERVE | MEM_COMMIT
        } else {
            MEM_RESERVE
        };
        let prot = if commit { PAGE_READWRITE } else { PAGE_NOACCESS };

        if aligned_align <= WIN_ALLOC_GRANULARITY {
            // SAFETY: `aligned_size > 0` (validated via `mi_core::align_up`); `VirtualAlloc`
            // returns either null or a 64 KiB-aligned region of `aligned_size` bytes.
            let raw = unsafe { virtual_alloc_with_retry(ptr::null_mut(), aligned_size, alloc_flags, prot) };
            let ptr = NonNull::new(raw.cast::<u8>()).ok_or(OsError::OutOfMemory)?;
            if ptr.as_ptr().addr() % aligned_align != 0 {
                // SAFETY: `raw` was just returned by `VirtualAlloc` with `MEM_RESERVE`.
                unsafe {
                    let _ = VirtualFree(raw, 0, MEM_RELEASE);
                }
                return Err(OsError::OsFailure);
            }
            return Ok(OsAllocInfo {
                ptr,
                size: aligned_size,
                is_committed: commit,
                is_zero: true,
                is_large: false,
            });
        }

        // Prefer atomic `VirtualAlloc2` on Windows 10 RS4+ (`src/prim/windows/prim.c`).
        if let Some(va2) = resolve_virtual_alloc2() {
            let mut req = MemAddressRequirements {
                lowest_starting_address: ptr::null_mut(),
                highest_ending_address: ptr::null_mut(),
                alignment: aligned_align,
            };
            let mut ext = MemExtendedParameter {
                type_and_reserved: MEM_EXTENDED_PARAMETER_ADDRESS_REQUIREMENTS,
                pointer: (&raw mut req).cast(),
            };
            // SAFETY: `aligned_size > 0`, `aligned_align` is a power of two, and `ext` points to a
            // valid `MemAddressRequirements` struct for the duration of the syscall.
            let raw = unsafe {
                va2(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    aligned_size,
                    alloc_flags,
                    prot,
                    &raw mut ext,
                    1,
                )
            };
            if let Some(ptr) = NonNull::new(raw.cast::<u8>()) {
                return Ok(OsAllocInfo {
                    ptr,
                    size: aligned_size,
                    is_committed: commit,
                    is_zero: true,
                    is_large: false,
                });
            }
        }

        // Fallback for older Windows: probe-and-reserve loop.
        let reserve_size = aligned_size
            .checked_add(aligned_align)
            .ok_or(OsError::InvalidSize)?;
        for _ in 0..OVERALIGNED_PROBE_ATTEMPTS {
            // SAFETY: `reserve_size > 0`; reserving `aligned_size + aligned_align` finds a free window.
            let probe =
                unsafe { VirtualAlloc(ptr::null_mut(), reserve_size, MEM_RESERVE, PAGE_NOACCESS) };
            if probe.is_null() {
                return Err(OsError::OutOfMemory);
            }
            let base_addr = probe.addr();
            // SAFETY: `probe` was just returned by `VirtualAlloc(..., MEM_RESERVE)`.
            unsafe {
                let _ = VirtualFree(probe, 0, MEM_RELEASE);
            }
            let Some(aligned_addr) = mi_core::align_up(base_addr, aligned_align) else {
                return Err(OsError::InvalidSize);
            };
            let hint = probe.with_addr(aligned_addr);
            // SAFETY: `hint` is `aligned_align`-aligned (verified by `mi_core::align_up`).
            let raw = unsafe { VirtualAlloc(hint, aligned_size, alloc_flags, prot) };
            if let Some(ptr) = NonNull::new(raw.cast::<u8>()) {
                return Ok(OsAllocInfo {
                    ptr,
                    size: aligned_size,
                    is_committed: commit,
                    is_zero: true,
                    is_large: false,
                });
            }
        }
        Err(OsError::OutOfMemory)
    }

    unsafe fn reserve_huge_os_pages(
        &self,
        size: usize,
        numa_node: i32,
    ) -> Result<OsAllocInfo, OsError> {
        if size == 0 {
            return Err(OsError::InvalidSize);
        }
        // SAFETY: `GetLargePageMinimum` is a thread-safe Win32 query with no preconditions.
        let large_min = unsafe { GetLargePageMinimum() };
        if large_min == 0 || !large_min.is_power_of_two() {
            return Err(OsError::OutOfMemory);
        }
        let aligned = mi_core::align_up(size, large_min).ok_or(OsError::InvalidSize)?;
        let mut raw = ptr::null_mut();
        if numa_node >= 0 {
            let sym = resolve_kernel32_sym(c"VirtualAllocExNuma");
            if !sym.is_null() {
                // SAFETY: `VirtualAllocExNuma` in `kernel32.dll` matches `VirtualAllocExNumaFn`.
                let va_numa: VirtualAllocExNumaFn = unsafe { core::mem::transmute(sym) };
                // SAFETY: `GetCurrentProcess()` is valid and `aligned` is a multiple of `large_min`.
                raw = unsafe {
                    va_numa(
                        GetCurrentProcess(),
                        ptr::null_mut(),
                        aligned,
                        MEM_RESERVE | MEM_COMMIT | MEM_LARGE_PAGES,
                        PAGE_READWRITE,
                        numa_node as u32,
                    )
                };
            }
        }
        if raw.is_null() {
            // SAFETY: `aligned` is a non-zero multiple of `GetLargePageMinimum()`.
            raw = unsafe {
                VirtualAlloc(
                    ptr::null_mut(),
                    aligned,
                    MEM_RESERVE | MEM_COMMIT | MEM_LARGE_PAGES,
                    PAGE_READWRITE,
                )
            };
        }
        let ptr = NonNull::new(raw.cast::<u8>()).ok_or(OsError::OutOfMemory)?;
        Ok(OsAllocInfo {
            ptr,
            size: aligned,
            is_committed: true,
            is_zero: true,
            is_large: true,
        })
    }

    unsafe fn free(&self, ptr: NonNull<u8>, _size: usize, _align: usize) {
        // SAFETY: Caller guarantees `ptr` is the base address of a live `VirtualAlloc` reservation.
        unsafe {
            let _ = VirtualFree(ptr.as_ptr().cast(), 0, MEM_RELEASE);
        }
    }

    unsafe fn decommit(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid page-aligned subrange.
        let ok = unsafe { VirtualFree(ptr.as_ptr().cast(), size, MEM_DECOMMIT) };
        if ok != 0 { Ok(()) } else { Err(OsError::OsFailure) }
    }

    unsafe fn recommit(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid reserved page-aligned subrange.
        let res = unsafe {
            virtual_alloc_with_retry(ptr.as_ptr().cast(), size, MEM_COMMIT, PAGE_READWRITE)
        };
        if !res.is_null() {
            Ok(())
        } else {
            Err(OsError::OutOfMemory)
        }
    }

    unsafe fn reset(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid committed page-aligned subrange.
        let res = unsafe { VirtualAlloc(ptr.as_ptr().cast(), size, MEM_RESET, PAGE_READWRITE) };
        if !res.is_null() {
            Ok(())
        } else {
            Err(OsError::OsFailure)
        }
    }

    unsafe fn protect(&self, ptr: NonNull<u8>, size: usize, prot: OsProtect) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        let win_prot = match prot {
            OsProtect::NoAccess => PAGE_NOACCESS,
            OsProtect::ReadWrite => PAGE_READWRITE,
        };
        let mut old_prot: u32 = 0;
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid committed page-aligned subrange.
        let ok = unsafe { VirtualProtect(ptr.as_ptr().cast(), size, win_prot, &raw mut old_prot) };
        if ok != 0 { Ok(()) } else { Err(OsError::OsFailure) }
    }

    fn clock_now_ms(&self) -> u64 {
        let mut counter: i64 = 0;
        let mut freq: i64 = 0;
        // SAFETY: `counter` and `freq` are valid writable stack `i64`s.
        let ok = unsafe {
            QueryPerformanceFrequency(&raw mut freq) != 0
                && QueryPerformanceCounter(&raw mut counter) != 0
        };
        if !ok || freq <= 0 || counter <= 0 {
            return 0;
        }
        let c = counter as u64;
        let f = freq as u64;
        let secs = c / f;
        let rem = c % f;
        secs.saturating_mul(1000)
            .saturating_add(rem.saturating_mul(1000) / f)
    }

    fn fill_random(&self, buf: &mut [u8]) -> Result<(), OsError> {
        for chunk in buf.chunks_mut(u32::MAX as usize) {
            // SAFETY: `chunk` is a valid writable byte slice of length `<= u32::MAX`.
            let status = unsafe {
                BCryptGenRandom(
                    ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status < 0 {
                return Err(OsError::OsFailure);
            }
        }
        Ok(())
    }

    fn current_thread_id(&self) -> usize {
        // SAFETY: `GetCurrentThreadId` is a thread-safe Win32 query with no preconditions.
        unsafe { GetCurrentThreadId() as usize }
    }

    fn numa_node_count(&self) -> usize {
        let sym = resolve_kernel32_sym(c"GetNumaHighestNodeNumber");
        if sym.is_null() {
            return 1;
        }
        // SAFETY: `GetNumaHighestNodeNumber` matches `GetNumaHighestNodeNumberFn`.
        let f: GetNumaHighestNodeNumberFn = unsafe { core::mem::transmute(sym) };
        let mut highest = 0u32;
        // SAFETY: `highest` is a valid writable `u32`.
        if unsafe { f(&raw mut highest) } != 0 {
            (highest as usize).saturating_add(1).max(1)
        } else {
            1
        }
    }

    fn current_numa_node(&self) -> i32 {
        let sym_proc = resolve_kernel32_sym(c"GetCurrentProcessorNumberEx");
        let sym_node = resolve_kernel32_sym(c"GetNumaProcessorNodeEx");
        if sym_proc.is_null() || sym_node.is_null() {
            return 0;
        }
        // SAFETY: `GetCurrentProcessorNumberEx` and `GetNumaProcessorNodeEx` match their Win32 ABIs.
        unsafe {
            let get_proc: GetCurrentProcessorNumberExFn = core::mem::transmute(sym_proc);
            let get_node: GetNumaProcessorNodeExFn = core::mem::transmute(sym_node);
            let mut pnum = ProcessorNumber {
                group: 0,
                number: 0,
                reserved: 0,
            };
            get_proc(&raw mut pnum);
            let mut node = 0u16;
            if get_node(&raw const pnum, &raw mut node) != 0 {
                i32::from(node)
            } else {
                0
            }
        }
    }

    fn set_retry_on_oom_ms(&self, ms: u64) {
        RETRY_ON_OOM_MS.store(ms, Ordering::Relaxed);
    }
}
