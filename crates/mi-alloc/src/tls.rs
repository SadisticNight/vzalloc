//! Lock-free fast-path TLS storage (`std` feature) with zero-overhead pointer load and OS-backed storage.

extern crate std;

use core::cell::Cell;
use core::mem::{align_of, size_of};
use core::ptr::{self, NonNull};
use std::sync::OnceLock;

use mi_core::WORD_SIZE;
use mi_sys::{NativeOsMemory, OsMemory};

use crate::page::Page;
use crate::page_map::PageMap;
use crate::subproc::{Subproc, SubprocStats};
use crate::theap::Theap;

/// Native OS [`Subproc`] type used by TLS and the C ABI.
pub type NativeSubproc = Subproc<NativeOsMemory>;

/// Native OS [`Theap`] type used by TLS and the C ABI.
pub type NativeTheap = Theap<'static, NativeOsMemory>;

const SENTINEL_NONE: usize = 0;
const SENTINEL_INIT: usize = 1;
const SENTINEL_DEAD: usize = 3;

#[cfg(all(windows, target_arch = "x86_64", not(miri)))]
mod fast_tls {
    use core::cell::Cell;
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicU32, Ordering};

    use mi_sys::NativeOsMemory;

    use super::{Theap, TLS_HEAP_PTR};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn TlsAlloc() -> u32;
        fn TlsFree(slot: u32) -> i32;
        fn TlsSetValue(slot: u32, val: *mut c_void) -> i32;
    }

    static FAST_TLS_SLOT: AtomicU32 = AtomicU32::new(u32::MAX);

    #[cold]
    #[inline(never)]
    fn init_slot() -> u32 {
        // SAFETY: `TlsAlloc` takes no pointers and returns either a valid slot index or `u32::MAX`.
        let allocated = unsafe { TlsAlloc() };
        if allocated == u32::MAX {
            return u32::MAX;
        }
        match FAST_TLS_SLOT.compare_exchange(
            u32::MAX,
            allocated,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => allocated,
            Err(existing) => {
                // SAFETY: `allocated` was just returned by `TlsAlloc` and lost the init race.
                unsafe {
                    let _ = TlsFree(allocated);
                }
                existing
            }
        }
    }

    #[inline(always)]
    fn slot() -> u32 {
        let s = FAST_TLS_SLOT.load(Ordering::Acquire);
        if s != u32::MAX {
            s
        } else {
            init_slot()
        }
    }

    #[inline(always)]
    pub(super) fn get() -> *mut Theap<'static, NativeOsMemory> {
        let slot = FAST_TLS_SLOT.load(Ordering::Acquire);
        if let Some(off) = mi_core::teb_tls_slot_offset(slot) {
            let val: *mut Theap<'static, NativeOsMemory>;
            // SAFETY: `mi_core::teb_tls_slot_offset(slot)` bounds `off` to `TEB.TlsSlots[slot]`
            // on Windows x64 (`gs:[0x1480 + slot * 8]`), which is always readable for a live `TlsAlloc` slot.
            unsafe {
                core::arch::asm!(
                    "mov {out}, gs:[{off}]",
                    off = in(reg) off,
                    out = out(reg) val,
                    options(nostack, readonly, preserves_flags),
                );
            }
            return val;
        }
        TLS_HEAP_PTR.with(Cell::get)
    }

    #[inline]
    pub(super) fn set(ptr: *mut Theap<'static, NativeOsMemory>) {
        let slot = slot();
        if mi_core::teb_tls_slot_offset(slot).is_some() {
            // SAFETY: `slot` was returned by `TlsAlloc` and `ptr` is stored as an opaque TLS value.
            unsafe {
                let _ = TlsSetValue(slot, ptr.cast());
            }
        }
        let _ = TLS_HEAP_PTR.try_with(|c| c.set(ptr));
    }

    #[inline]
    pub(super) fn is_active() -> bool {
        let slot = FAST_TLS_SLOT.load(Ordering::Acquire);
        mi_core::teb_tls_slot_offset(slot).is_some()
    }
}

#[cfg(not(all(windows, target_arch = "x86_64", not(miri))))]
mod fast_tls {
    use core::cell::Cell;

    use mi_sys::NativeOsMemory;

    use super::{Theap, TLS_HEAP_PTR};

    #[inline(always)]
    pub(super) fn get() -> *mut Theap<'static, NativeOsMemory> {
        TLS_HEAP_PTR.with(Cell::get)
    }

    #[inline]
    pub(super) fn set(ptr: *mut Theap<'static, NativeOsMemory>) {
        let _ = TLS_HEAP_PTR.try_with(|c| c.set(ptr));
    }

    #[inline]
    pub(super) fn is_active() -> bool {
        false
    }
}

static GLOBAL_PAGE_MAP: PageMap = PageMap::new();
static NATIVE_SUBPROC: OnceLock<Subproc<NativeOsMemory>> = OnceLock::new();

#[cfg(not(miri))]
extern "C" fn vzalloc_process_exit() {
    if let Some(sub) = NATIVE_SUBPROC.get() {
        if crate::option_is_enabled(crate::MiOption::ShowStats) {
            let stats = sub.detailed_stats();
            let _ = stats.format_report(&mut Diagnostics);
        }
        if sub.destroy_on_exit() {
            let _ = sub.purge(true);
        }
    }
}

fn native_subproc() -> &'static Subproc<NativeOsMemory> {
    NATIVE_SUBPROC.get_or_init(|| {
        crate::options_init_from_env();
        let subproc = Subproc::new_with_shared_page_map(NativeOsMemory::new(), &GLOBAL_PAGE_MAP);
        crate::apply_options_to_subproc(&subproc);
        let reserve_bytes = crate::option_get_size(crate::MiOption::ReserveOsMemory);
        if reserve_bytes > 0 {
            let _ = subproc.reserve_os_arena(
                reserve_bytes,
                true,
                crate::option_is_enabled(crate::MiOption::AllowLargeOsPages),
                false,
            );
        }
        let huge_pages = crate::option_get(crate::MiOption::ReserveHugeOsPages);
        if huge_pages > 0 {
            let numa = crate::option_get(crate::MiOption::ReserveHugeOsPagesAt) as i32;
            let _ = subproc.reserve_huge_os_pages_startup(huge_pages as usize, numa);
        }
        if crate::option_is_enabled(crate::MiOption::Verbose)
            && crate::options::try_consume_warning_slot()
        {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "vzalloc: initialized (numa_nodes={}, allow_thp={})",
                subproc.os().numa_node_count(),
                crate::option_is_enabled(crate::MiOption::AllowThp)
            );
        }
        #[cfg(not(miri))]
        {
            unsafe extern "C" {
                fn atexit(cb: extern "C" fn()) -> core::ffi::c_int;
            }
            // SAFETY: `vzalloc_process_exit` is a valid `extern "C" fn()` with no preconditions.
            unsafe {
                let _ = atexit(vzalloc_process_exit);
            }
        }
        subproc
    })
}

/// Returns the active [`Subproc`] for the calling thread (defaults to the main native `Subproc`).
#[must_use]
pub fn tls_current_subproc() -> &'static Subproc<NativeOsMemory> {
    let p = ACTIVE_SUBPROC
        .try_with(Cell::get)
        .unwrap_or(ptr::null());
    if p.is_null() {
        native_subproc()
    } else {
        // SAFETY: `ACTIVE_SUBPROC` is only set to null or a live `Subproc<NativeOsMemory>`
        // registered via `tls_subproc_add_current_thread`.
        unsafe { &*p }
    }
}

struct TlsCleanup {
    heap: Cell<*mut Theap<'static, NativeOsMemory>>,
    os_size: Cell<usize>,
}

impl TlsCleanup {
    const fn new() -> Self {
        Self {
            heap: Cell::new(ptr::null_mut()),
            os_size: Cell::new(0),
        }
    }
}

impl Drop for TlsCleanup {
    fn drop(&mut self) {
        fast_tls::set(SENTINEL_DEAD as *mut _);
        let ptr = self.heap.replace(ptr::null_mut());
        let os_size = self.os_size.replace(0);
        if ptr.addr() > SENTINEL_DEAD {
            // SAFETY: `ptr` was initialized in place via `ptr::write` in `init_tls_heap`.
            unsafe {
                ptr::drop_in_place(ptr);
            }
            if crate::option_is_enabled(crate::MiOption::ShowStats) {
                let stats = native_subproc().detailed_stats();
                if stats.threads.current == 0 {
                    let _ = stats.format_report(&mut Diagnostics);
                }
            }
            if let Some(base) = NonNull::new(ptr.cast::<u8>()) {
                // SAFETY: `base` and `os_size` match `os.alloc_aligned` in `init_tls_heap`.
                unsafe {
                    NativeOsMemory::new().free(
                        base,
                        os_size,
                        align_of::<Theap<'static, NativeOsMemory>>(),
                    );
                }
            }
        }
    }
}

std::thread_local! {
    #[allow(
        clippy::missing_const_for_thread_local,
        reason = "TLS_HEAP_PTR already uses `const { Cell::new(...) }`"
    )]
    static TLS_HEAP_PTR: Cell<*mut Theap<'static, NativeOsMemory>> = const { Cell::new(ptr::null_mut()) };
    #[allow(
        clippy::missing_const_for_thread_local,
        reason = "ACTIVE_SUBPROC already uses `const { Cell::new(...) }`"
    )]
    static ACTIVE_SUBPROC: Cell<*const Subproc<NativeOsMemory>> = const { Cell::new(ptr::null()) };
    #[allow(
        clippy::missing_const_for_thread_local,
        reason = "TLS_CLEANUP already uses `const { TlsCleanup::new() }`; implements Drop for thread exit"
    )]
    static TLS_CLEANUP: TlsCleanup = const { TlsCleanup::new() };
}

#[cold]
#[inline(never)]
fn init_tls_heap() -> *mut Theap<'static, NativeOsMemory> {
    let cur = fast_tls::get().addr();
    if cur != SENTINEL_NONE {
        return ptr::null_mut();
    }
    fast_tls::set(SENTINEL_INIT as *mut _);

    let subproc = tls_current_subproc();
    let size = size_of::<Theap<'static, NativeOsMemory>>();
    let align = align_of::<Theap<'static, NativeOsMemory>>();
    // SAFETY: Allocate `Theap` storage directly from OS (zero global heap recursion).
    let Ok(info) = (unsafe { subproc.os().alloc_aligned(size, align) }) else {
        fast_tls::set(ptr::null_mut());
        return ptr::null_mut();
    };
    let heap_ptr = info.ptr.as_ptr().cast::<Theap<'static, NativeOsMemory>>();
    // SAFETY: `info.ptr` is page-aligned (`>= align_of::<Theap>()`) and `info.size >= size_of::<Theap>()`.
    unsafe {
        heap_ptr.write(Theap::new(subproc));
    }

    let registered = TLS_CLEANUP.try_with(|cleanup| {
        cleanup.heap.set(heap_ptr);
        cleanup.os_size.set(info.size);
    });
    if registered.is_err() {
        // SAFETY: Thread is already tearing down; drop and free `heap_ptr` immediately.
        unsafe {
            ptr::drop_in_place(heap_ptr);
            subproc.os().free(info.ptr, info.size, align);
        }
        fast_tls::set(SENTINEL_DEAD as *mut _);
        return ptr::null_mut();
    }

    fast_tls::set(heap_ptr);
    heap_ptr
}

#[cold]
#[inline(never)]
fn tls_alloc_slow(size: usize, align: usize) -> *mut u8 {
    let cur = fast_tls::get();
    let heap = if cur.addr() == SENTINEL_NONE {
        init_tls_heap()
    } else if cur.addr() > SENTINEL_DEAD {
        cur
    } else {
        ptr::null_mut()
    };
    if !heap.is_null() {
        // SAFETY: `heap` is an exclusive thread-local `Theap` live for the current call.
        let theap = unsafe { &mut *heap };
        return if align <= WORD_SIZE {
            theap.alloc(size)
        } else {
            theap.alloc_aligned(size, align)
        };
    }
    tls_current_subproc()
        .alloc_huge_page(size, align, 1)
        .unwrap_or(ptr::null_mut())
}

#[cold]
#[inline(never)]
unsafe fn tls_dealloc_slow(ptr: *mut u8) {
    let raw_addr = if cfg!(feature = "hw-sec") {
        crate::hw_sec::mte_strip_tag(ptr.addr())
    } else {
        ptr.addr()
    };
    // SAFETY: a live allocation pins the page_map_l1_index entry until its free.
    let page = unsafe { GLOBAL_PAGE_MAP.lookup_live(raw_addr as u64) };
    if !page.is_null() {
        // SAFETY: `page` is valid in `GLOBAL_PAGE_MAP` and `ptr` is a live block.
        unsafe {
            let owner_sub = if !(*page).subproc_ptr.is_null() {
                &*((*page).subproc_ptr.cast::<Subproc<NativeOsMemory>>())
            } else {
                native_subproc()
            };
            if (*page).is_huge {
                owner_sub.free_huge_page(page);
            } else {
                let block = if (*page).has_aligned {
                    Page::block_start_raw(page, raw_addr).unwrap_or(ptr)
                } else {
                    ptr
                };
                owner_sub.record_bin_free((*page).bin as usize, (*page).block_size);
                Page::free_remote_raw(page, block);
            }
        }
    }
}

/// Allocates `size` bytes from the calling thread's TLS [`Theap`] (fast path: single TLS pointer load).
#[inline(always)]
pub fn tls_alloc(size: usize) -> *mut u8 {
    let ptr = fast_tls::get();
    if ptr.addr() > SENTINEL_DEAD {
        // SAFETY: `ptr` is a valid thread-local `Theap` owned exclusively by this thread.
        return unsafe { (*ptr).alloc(size) };
    }
    tls_alloc_slow(size, WORD_SIZE)
}

/// Allocates `size` bytes aligned to `align` from the calling thread's TLS [`Theap`].
#[inline]
pub fn tls_alloc_aligned(size: usize, align: usize) -> *mut u8 {
    let ptr = fast_tls::get();
    if ptr.addr() > SENTINEL_DEAD {
        // SAFETY: `ptr` is a valid thread-local `Theap` owned exclusively by this thread.
        return unsafe { (*ptr).alloc_aligned(size, align) };
    }
    tls_alloc_slow(size, align)
}

/// Zero-aware allocation from the calling thread's TLS [`Theap`].
#[inline(always)]
pub fn tls_alloc_zeroed(size: usize, align: usize) -> *mut u8 {
    if align <= WORD_SIZE {
        let ptr = fast_tls::get();
        if ptr.addr() > SENTINEL_DEAD {
            // SAFETY: `ptr` is a valid thread-local `Theap` owned exclusively by this thread.
            return unsafe { (*ptr).alloc_zeroed(size) };
        }
    }
    let p = tls_alloc_aligned(size, align);
    if !p.is_null() && size > 0 {
        // SAFETY: `p` owns at least `size` writable bytes.
        unsafe {
            ptr::write_bytes(p, 0, size);
        }
    }
    p
}

/// Frees `ptr` via the calling thread's TLS [`Theap`], or lock-free via [`Subproc`] during teardown/reentrancy.
///
/// # Safety
/// `ptr` must be null or a live pointer previously returned by [`tls_alloc`] / [`tls_alloc_aligned`]
/// and not yet freed.
#[inline(always)]
pub unsafe fn tls_dealloc(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let heap = fast_tls::get();
    if heap.addr() > SENTINEL_DEAD {
        // SAFETY: `heap` is owned exclusively by this thread and `ptr` is live from `NATIVE_SUBPROC`.
        unsafe {
            (*heap).dealloc(ptr);
        }
        return;
    }
    // SAFETY: `ptr` is non-null and live from `NATIVE_SUBPROC`.
    unsafe {
        tls_dealloc_slow(ptr);
    }
}

/// Returns the usable block size in bytes for `ptr`, or `0` if null/unmapped.
///
/// # Safety
/// `ptr` must be null or a live pointer allocated from [`tls_alloc`] / [`tls_alloc_aligned`].
#[inline]
pub unsafe fn tls_usable_size(ptr: *mut u8) -> usize {
    if ptr.is_null() {
        return 0;
    }
    let addr = if cfg!(feature = "hw-sec") {
        crate::hw_sec::mte_strip_tag(ptr.addr())
    } else {
        ptr.addr()
    };
    // SAFETY: a live allocation pins the page_map_l1_index entry until its free.
    let page = unsafe { GLOBAL_PAGE_MAP.lookup_live(addr as u64) };
    if page.is_null() {
        return 0;
    }
    // SAFETY: `page` is a live initialized `Page` owning `ptr`.
    unsafe { Page::usable_size_for_ptr_raw(page, addr) }
}

/// Returns `true` if `ptr` belongs to a page owned by the calling thread's TLS [`Theap`].
#[must_use]
pub fn tls_check_owned(ptr: *const u8) -> bool {
    if ptr.is_null() {
        return false;
    }
    let heap = fast_tls::get();
    if heap.addr() > SENTINEL_DEAD {
        // SAFETY: `heap` is a valid thread-local `Theap` owned exclusively by this thread.
        return unsafe { (*heap).check_owned(ptr) };
    }
    false
}

/// Retires empty pages on the calling thread's TLS heap and purges expired arena slices.
pub fn tls_collect(force_purge: bool) -> usize {
    let heap = fast_tls::get();
    if heap.addr() > SENTINEL_DEAD {
        // SAFETY: `heap` is owned exclusively by this thread.
        return unsafe { (*heap).collect(force_purge) };
    }
    let sub = tls_current_subproc();
    if force_purge {
        sub.collect_abandoned();
    }
    sub.purge(force_purge)
}

/// Reduces thread-owned memory toward `target_thread_owned` bytes (`mi_collect_reduce`).
pub fn tls_collect_reduce(target_thread_owned: usize) -> usize {
    let heap = fast_tls::get();
    if heap.addr() > SENTINEL_DEAD {
        // SAFETY: `heap` is owned exclusively by this thread.
        return unsafe { (*heap).collect_reduce(target_thread_owned) };
    }
    tls_current_subproc().purge(target_thread_owned == 0)
}

/// Marks the calling thread's TLS heap as belonging to a threadpool (`mi_thread_set_in_threadpool`).
pub fn tls_set_in_threadpool() {
    tls_init_thread();
    let heap = fast_tls::get();
    if heap.addr() > SENTINEL_DEAD {
        // SAFETY: `heap` is owned exclusively by this thread.
        unsafe { (*heap).set_in_threadpool(true) };
    }
}

/// Returns a snapshot of the global native [`Subproc`] statistics.
#[must_use]
pub fn global_subproc_stats() -> SubprocStats {
    native_subproc().stats()
}

struct Diagnostics;

impl core::fmt::Write for Diagnostics {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        use std::io::Write;
        std::io::stderr()
            .write_all(text.as_bytes())
            .map_err(|_| core::fmt::Error)
    }
}

/// Publish the caller's counters and include all previously published threads.
pub fn global_detailed_stats() -> crate::MiStats {
    let heap = fast_tls::get();
    if heap.addr() > SENTINEL_DEAD {
        // SAFETY: the TLS sentinel invariant gives exclusive ownership of the live Theap.
        unsafe {
            (*heap).flush_stats();
        }
    }
    native_subproc().detailed_stats()
}

/// Export native sampled stacks into caller-owned storage.
pub fn global_profile(out: &mut [u8]) -> Option<usize> {
    native_subproc().profiler().export_pprof(out)
}

/// Allocate with an alignment constraint on the address plus offset.
pub fn tls_alloc_aligned_at(size: usize, align: usize, offset: usize) -> *mut u8 {
    if !align.is_power_of_two() {
        return ptr::null_mut();
    }
    if offset.is_multiple_of(align) {
        return tls_alloc_aligned(size, align);
    }
    let mut heap = fast_tls::get();
    if heap.addr() == SENTINEL_NONE {
        heap = init_tls_heap()
    }
    if heap.addr() > SENTINEL_DEAD {
        // SAFETY: the TLS sentinel guarantees exclusive ownership. mi_core::align_up bounds the offset layout.
        return unsafe { (*heap).alloc_aligned_at(size, align, offset) };
    }
    tls_current_subproc()
        .alloc_huge_page_at(size, align, offset, 1)
        .unwrap_or(ptr::null_mut())
}

/// Check registered slices without dereferencing the queried address.
pub fn tls_in_heap_region(addr: usize) -> bool {
    !GLOBAL_PAGE_MAP.lookup(addr as u64).is_null()
}

/// Returns the owning [`NativeTheap`] for `ptr` in O(1), or null if not in managed heap memory (`mi_heap_of`).
#[must_use]
pub fn tls_heap_of(ptr: *const u8) -> *mut NativeTheap {
    if ptr.is_null() {
        return ptr::null_mut();
    }
    let addr = if cfg!(feature = "hw-sec") {
        crate::hw_sec::mte_strip_tag(ptr.addr())
    } else {
        ptr.addr()
    };
    let page = GLOBAL_PAGE_MAP.lookup(addr as u64);
    if page.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `page` was resolved via `GLOBAL_PAGE_MAP` and `in_bounds_raw` validates `addr`.
    unsafe {
        if !Page::in_bounds_raw(page, addr) {
            return ptr::null_mut();
        }
        (*page).owner_heap_ptr.load(core::sync::atomic::Ordering::Acquire).cast()
    }
}

/// Returns the calling thread's backing default [`Theap`], initializing TLS if needed.
pub fn tls_get_backing_heap() -> *mut Theap<'static, NativeOsMemory> {
    let existing = TLS_CLEANUP
        .try_with(|c| c.heap.get())
        .unwrap_or(ptr::null_mut());
    if !existing.is_null() {
        return existing;
    }
    if fast_tls::get().addr() == SENTINEL_NONE {
        let _ = init_tls_heap();
    }
    TLS_CLEANUP
        .try_with(|c| c.heap.get())
        .unwrap_or(ptr::null_mut())
}

/// Returns the calling thread's currently active default [`Theap`].
pub fn tls_get_default_heap() -> *mut Theap<'static, NativeOsMemory> {
    let cur = fast_tls::get();
    if cur.addr() == SENTINEL_NONE {
        return init_tls_heap();
    }
    if cur.addr() > SENTINEL_DEAD {
        cur
    } else {
        tls_get_backing_heap()
    }
}

/// Sets the calling thread's active default [`Theap`] (`mi_heap_set_default`), returning the previous one.
///
/// # Safety
/// `heap` must be null or point to a live `Theap` owned by the calling thread.
pub unsafe fn tls_set_default_heap(
    heap: *mut Theap<'static, NativeOsMemory>,
) -> *mut Theap<'static, NativeOsMemory> {
    let prev = tls_get_default_heap();
    let backing = tls_get_backing_heap();
    let next = if heap.is_null() || heap == backing {
        backing
    } else {
        heap
    };
    if !next.is_null() {
        fast_tls::set(next);
    }
    prev
}

/// Allocates a new first-class [`Theap`] attached to the calling thread's current [`Subproc`].
pub fn tls_heap_new_ex(
    heap_tag: i32,
    allow_destroy: bool,
    arena_id: usize,
) -> *mut Theap<'static, NativeOsMemory> {
    let subproc = tls_current_subproc();
    if arena_id != 0 && subproc.arena_area(arena_id).is_none() {
        return ptr::null_mut();
    }
    let os = NativeOsMemory::new();
    let size = size_of::<Theap<'static, NativeOsMemory>>();
    let align = align_of::<Theap<'static, NativeOsMemory>>();
    // SAFETY: `size` and `align` are non-zero compile-time layout constants of `Theap`.
    let Ok(info) = (unsafe { os.alloc_aligned(size, align) }) else {
        return ptr::null_mut();
    };
    let heap_ptr = info.ptr.as_ptr().cast::<Theap<'static, NativeOsMemory>>();
    // SAFETY: `info.ptr` is aligned to `>= align_of::<Theap>()` and has `info.size >= size_of::<Theap>()`.
    unsafe {
        heap_ptr.write(Theap::new_ex(subproc, heap_tag, allow_destroy, arena_id));
    }
    heap_ptr
}

/// Deletes or destroys a custom [`Theap`] created by [`tls_heap_new_ex`].
///
/// # Safety
/// `heap` must be null or a live pointer returned by [`tls_heap_new_ex`].
pub unsafe fn tls_heap_close(heap: *mut Theap<'static, NativeOsMemory>, destroy: bool) {
    if heap.is_null() || heap == tls_get_backing_heap() {
        return;
    }
    if fast_tls::get() == heap {
        let backing = tls_get_backing_heap();
        fast_tls::set(if backing.is_null() {
            ptr::null_mut()
        } else {
            backing
        });
    }
    let os = NativeOsMemory::new();
    let align = align_of::<Theap<'static, NativeOsMemory>>();
    let Some(os_size) = mi_core::align_up(size_of::<Theap<'static, NativeOsMemory>>(), os.page_size())
    else {
        return;
    };
    // SAFETY: Caller transfers exclusive ownership of `heap` from `tls_heap_new_ex`.
    unsafe {
        let val = heap.read();
        if destroy {
            val.destroy();
        } else {
            val.delete();
        }
        if let Some(base) = NonNull::new(heap.cast::<u8>()) {
            os.free(base, os_size, align);
        }
    }
}

/// Returns a pointer to the main process [`Subproc`].
#[must_use]
pub fn tls_subproc_main() -> *mut Subproc<NativeOsMemory> {
    (native_subproc() as *const Subproc<NativeOsMemory>).cast_mut()
}

/// Allocates a new isolated [`Subproc`] sharing the process-global [`PageMap`].
#[must_use]
pub fn tls_subproc_new() -> *mut Subproc<NativeOsMemory> {
    let _ = native_subproc();
    let os = NativeOsMemory::new();
    let size = size_of::<Subproc<NativeOsMemory>>();
    let align = align_of::<Subproc<NativeOsMemory>>();
    // SAFETY: `size` and `align` are non-zero compile-time layout constants of `Subproc`.
    let Ok(info) = (unsafe { os.alloc_aligned(size, align) }) else {
        return ptr::null_mut();
    };
    let ptr = info.ptr.as_ptr().cast::<Subproc<NativeOsMemory>>();
    // SAFETY: `info.ptr` is aligned to `>= align_of::<Subproc>()` and has `info.size >= size_of::<Subproc>()`.
    unsafe {
        ptr.write(Subproc::new_with_shared_page_map(
            NativeOsMemory::new(),
            &GLOBAL_PAGE_MAP,
        ));
        crate::apply_options_to_subproc(&*ptr);
    }
    ptr
}

/// Destroys an isolated [`Subproc`] created by [`tls_subproc_new`].
///
/// # Safety
/// `subproc` must be null or a live pointer returned by [`tls_subproc_new`] with no active threads.
pub unsafe fn tls_subproc_delete(subproc: *mut Subproc<NativeOsMemory>) {
    if subproc.is_null() || core::ptr::eq(subproc, native_subproc()) {
        return;
    }
    let os = NativeOsMemory::new();
    let align = align_of::<Subproc<NativeOsMemory>>();
    let Some(os_size) =
        mi_core::align_up(size_of::<Subproc<NativeOsMemory>>(), os.page_size())
    else {
        return;
    };
    // SAFETY: Caller guarantees no threads or heaps remain attached to `subproc`.
    unsafe {
        ptr::drop_in_place(subproc);
        if let Some(base) = NonNull::new(subproc.cast::<u8>()) {
            os.free(base, os_size, align);
        }
    }
}

/// Binds the calling thread to `subproc` (`mi_subproc_add_current_thread`).
///
/// # Safety
/// `subproc` must be null (selects main subproc) or a live pointer from [`tls_subproc_new`].
pub unsafe fn tls_subproc_add_current_thread(subproc: *const Subproc<NativeOsMemory>) {
    let target: *const Subproc<NativeOsMemory> = if subproc.is_null() {
        native_subproc()
    } else {
        subproc
    };
    let prev = ACTIVE_SUBPROC.try_with(|c| c.replace(target)).unwrap_or(ptr::null());
    if prev == target {
        return;
    }
    let _ = TLS_CLEANUP.try_with(|cleanup| {
        let old_heap = cleanup.heap.replace(ptr::null_mut());
        let old_size = cleanup.os_size.replace(0);
        if old_heap.addr() > SENTINEL_DEAD {
            fast_tls::set(ptr::null_mut());
            // SAFETY: `old_heap` was owned exclusively by this thread via `init_tls_heap`.
            unsafe {
                ptr::drop_in_place(old_heap);
                if let Some(base) = NonNull::new(old_heap.cast::<u8>()) {
                    NativeOsMemory::new().free(
                        base,
                        old_size,
                        align_of::<Theap<'static, NativeOsMemory>>(),
                    );
                }
            }
        }
    });
}

/// Initialize environment defaults before applying a programmatic change.
pub fn tls_set_option(opt: crate::MiOption, value: i64) {
    let sub = native_subproc();
    crate::option_set(opt, value);
    crate::apply_options_to_subproc(sub);
}

/// Initialize environment defaults and set a default option value if not yet initialized.
pub fn tls_set_option_default(opt: crate::MiOption, value: i64) {
    let sub = native_subproc();
    crate::option_set_default(opt, value);
    crate::apply_options_to_subproc(sub);
}

/// Observe environment options even before the first allocation.
pub fn tls_get_option(opt: crate::MiOption) -> i64 {
    let _ = native_subproc();
    crate::option_get(opt)
}

/// Ensure the global native subproc is initialized.
pub fn tls_init_process() {
    let _ = native_subproc();
}

/// Ensure the calling thread's TLS heap is initialized.
pub fn tls_init_thread() {
    let cur = fast_tls::get();
    if cur.addr() == SENTINEL_NONE {
        let _ = init_tls_heap();
    }
}

/// Returns `true` if the fast TEB-slot TLS path is active on this target.
#[must_use]
pub fn tls_fast_slot_active() -> bool {
    fast_tls::is_active()
}

/// Returns the current value of `opt` as a byte size (scaling KiB options by 1024).
#[must_use]
pub fn tls_get_option_size(opt: crate::MiOption) -> usize {
    let val = tls_get_option(opt).max(0) as usize;
    match opt {
        crate::MiOption::ReserveOsMemory | crate::MiOption::ArenaReserve => val.saturating_mul(1024),
        _ => val,
    }
}

/// Formats all 37 `mi_option_t` options and their current values into `w`.
pub fn tls_format_options(w: &mut impl core::fmt::Write) -> core::fmt::Result {
    use crate::MiOption;
    const ENTRIES: [(MiOption, &str); 37] = [
        (MiOption::ShowErrors, "show_errors"),
        (MiOption::ShowStats, "show_stats"),
        (MiOption::Verbose, "verbose"),
        (MiOption::EagerCommit, "eager_commit"),
        (
            MiOption::DeprecatedEagerRegionCommit,
            "deprecated_eager_region_commit",
        ),
        (MiOption::PurgeDecommits, "purge_decommits"),
        (MiOption::AllowLargeOsPages, "allow_large_os_pages"),
        (MiOption::ReserveHugeOsPages, "reserve_huge_os_pages"),
        (MiOption::ReserveHugeOsPagesAt, "reserve_huge_os_pages_at"),
        (MiOption::ReserveOsMemory, "reserve_os_memory"),
        (
            MiOption::DeprecatedSegmentCache,
            "deprecated_segment_cache",
        ),
        (MiOption::DeprecatedPageReset, "deprecated_page_reset"),
        (MiOption::AbandonedPagePurge, "abandoned_page_purge"),
        (MiOption::EagerCommitDelay, "eager_commit_delay"),
        (
            MiOption::DeprecatedSegmentReset,
            "deprecated_segment_reset",
        ),
        (MiOption::PurgeDelay, "purge_delay"),
        (MiOption::UseNumaNodes, "use_numa_nodes"),
        (MiOption::DisallowOsAlloc, "disallow_os_alloc"),
        (MiOption::OsTag, "os_tag"),
        (MiOption::MaxErrors, "max_errors"),
        (MiOption::MaxWarnings, "max_warnings"),
        (MiOption::MaxSegmentReclaim, "max_segment_reclaim"),
        (MiOption::DestroyOnExit, "destroy_on_exit"),
        (MiOption::ArenaReserve, "arena_reserve"),
        (MiOption::ArenaPurgeMult, "arena_purge_mult"),
        (MiOption::ArenaEagerCommit, "arena_eager_commit"),
        (
            MiOption::AbandonedReclaimOnFree,
            "abandoned_reclaim_on_free",
        ),
        (MiOption::DisallowArenaAlloc, "disallow_arena_alloc"),
        (MiOption::RetryOnOom, "retry_on_oom"),
        (MiOption::VisitAbandoned, "visit_abandoned"),
        (MiOption::GuardedMin, "guarded_min"),
        (MiOption::GuardedMax, "guarded_max"),
        (MiOption::GuardedPrecise, "guarded_precise"),
        (MiOption::GuardedSampleRate, "guarded_sample_rate"),
        (MiOption::GuardedSampleSeed, "guarded_sample_seed"),
        (
            MiOption::TargetSegmentsPerThread,
            "target_segments_per_thread",
        ),
        (MiOption::GenericCollect, "generic_collect"),
    ];
    let _ = native_subproc();
    for (opt, name) in ENTRIES {
        let val = crate::option_get(opt);
        writeln!(w, "option '{name}': {val}")?;
    }
    Ok(())
}

/// Return the OS page size used by the native backend.
#[must_use]
pub fn tls_os_page_size() -> usize {
    native_subproc().os().page_size()
}

/// Publish this thread before resetting interval statistics.
pub fn reset_global_stats() {
    let _ = global_detailed_stats();
    native_subproc().counters().restart();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_tls_slot_isolation_across_threads() {
        tls_init_thread();
        let parent_ptr = fast_tls::get();
        assert!(parent_ptr.addr() > SENTINEL_DEAD);
        assert_eq!(parent_ptr, TLS_HEAP_PTR.with(Cell::get));
        #[cfg(all(windows, target_arch = "x86_64", not(miri)))]
        assert!(tls_fast_slot_active());

        let parent_addr = parent_ptr.addr();
        let handle = std::thread::spawn(move || {
            let initial = fast_tls::get();
            assert_ne!(initial.addr(), parent_addr);
            tls_init_thread();
            let child_ptr = fast_tls::get();
            assert!(child_ptr.addr() > SENTINEL_DEAD);
            assert_eq!(child_ptr, TLS_HEAP_PTR.with(Cell::get));
            assert_ne!(child_ptr.addr(), parent_addr);

            let p = tls_alloc(32);
            assert!(!p.is_null());
            // SAFETY: `p` was just allocated by `tls_alloc(32)` on this thread.
            unsafe { tls_dealloc(p) };
        });
        handle.join().expect("child thread panicked");

        assert_eq!(fast_tls::get().addr(), parent_addr);
        let p = tls_alloc(32);
        assert!(!p.is_null());
        // SAFETY: `p` was just allocated by `tls_alloc(32)` on this thread.
        unsafe { tls_dealloc(p) };
    }
}
