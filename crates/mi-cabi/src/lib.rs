//! C allocation interface. See include/mimalloc.h for ownership rules.
#![deny(unsafe_op_in_unsafe_fn)]

use core::sync::atomic::{AtomicBool, Ordering};
use core::{alloc::Layout, ptr};
use mi_alloc::tls::*;

pub(crate) const DEFAULT_ALIGN: usize = 16;

// Normal pages start on a 64-byte boundary. Rounding the request keeps
// every small block stride divisible by 16 even with tight-small-bins.
#[inline(always)]
fn default_request(n: usize) -> Option<usize> {
    mi_core::align_up(n.max(1), DEFAULT_ALIGN)
}

#[inline(always)]
pub(crate) fn allocate_tls(size: Option<usize>, align: usize, zero: bool) -> *mut u8 {
    let Some(n) = size else {
        return ptr::null_mut();
    };
    if explicit::shared() && Layout::from_size_align(n.max(1), align).is_ok() {
        // SAFETY: a null heap selects shared arena_gap storage only.
        let p = unsafe { explicit::allocate(ptr::null_mut(), n, align, zero) };
        if !p.is_null() {
            return p;
        }
    }
    if align == DEFAULT_ALIGN && n <= mi_core::SMALL_SIZE_MAX {
        let Some(request) = default_request(n) else {
            return ptr::null_mut();
        };
        return if zero {
            tls_alloc_zeroed(request, mi_core::WORD_SIZE)
        } else {
            tls_alloc(request)
        };
    }
    let n = n.max(1);
    if Layout::from_size_align(n, align).is_err() {
        return ptr::null_mut();
    }
    if zero {
        tls_alloc_zeroed(n, align)
    } else {
        tls_alloc_aligned(n, align)
    }
}

#[inline(always)]
fn allocate(size: Option<usize>, align: usize, zero: bool) -> *mut u8 {
    let h = heaps::active_custom_heap();
    if !h.is_null() {
        // SAFETY: active_custom_heap returns a live custom heap handle or null.
        return unsafe { heaps::alloc_on_heap(h, size, align, 0, zero) };
    }
    allocate_tls(size, align, zero)
}

unsafe fn resize(p: *mut u8, size: Option<usize>, align: usize, zero: bool) -> *mut u8 {
    let Some(n) = size else {
        return ptr::null_mut();
    };
    if Layout::from_size_align(n.max(1), align).is_err() {
        return ptr::null_mut();
    }
    // SAFETY: caller pins the live block indexed by mi_core::page_map_l1_index, or passes null.
    let old = unsafe { usable(p) };
    if !p.is_null() && n != 0 && n <= old && n >= old / 2 && p.addr().is_multiple_of(align) {
        return p;
    }
    // mimalloc returns a freeable block with a cleared first byte at size zero.
    let q = allocate(size, align, zero || n == 0);
    if !q.is_null() && !p.is_null() {
        // SAFETY: mi_core::page_map_l1_index resolves the live source. The fresh disjoint
        // destination holds n bytes and the copy is bounded by both capacities.
        unsafe {
            ptr::copy_nonoverlapping(p, q, n.min(old));
            release(p);
        }
    }
    q
}
#[no_mangle]
pub extern "C" fn mi_malloc(size: usize) -> *mut u8 {
    allocate(Some(size), DEFAULT_ALIGN, false)
}
#[no_mangle]
pub extern "C" fn mi_malloc_aligned(size: usize, alignment: usize) -> *mut u8 {
    allocate(Some(size), alignment, false)
}
#[no_mangle]
pub extern "C" fn mi_zalloc(size: usize) -> *mut u8 {
    allocate(Some(size), DEFAULT_ALIGN, true)
}
#[no_mangle]
pub extern "C" fn mi_zalloc_aligned(size: usize, alignment: usize) -> *mut u8 {
    allocate(Some(size), alignment, true)
}
#[no_mangle]
pub extern "C" fn mi_calloc(count: usize, size: usize) -> *mut u8 {
    allocate(mi_core::checked_mul_bytes(count, size), DEFAULT_ALIGN, true)
}
#[no_mangle]
pub extern "C" fn mi_calloc_aligned(count: usize, size: usize, alignment: usize) -> *mut u8 {
    allocate(mi_core::checked_mul_bytes(count, size), alignment, true)
}
#[no_mangle]
pub extern "C" fn mi_mallocn(count: usize, size: usize) -> *mut u8 {
    allocate(
        mi_core::checked_mul_bytes(count, size),
        DEFAULT_ALIGN,
        false,
    )
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_realloc(p: *mut u8, size: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { resize(p, Some(size), DEFAULT_ALIGN, false) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_realloc_aligned(p: *mut u8, size: usize, alignment: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { resize(p, Some(size), alignment, false) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_rezalloc(p: *mut u8, size: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { resize(p, Some(size), DEFAULT_ALIGN, true) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_rezalloc_aligned(p: *mut u8, size: usize, alignment: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { resize(p, Some(size), alignment, true) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_recalloc(p: *mut u8, count: usize, size: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe {
        resize(
            p,
            mi_core::checked_mul_bytes(count, size),
            DEFAULT_ALIGN,
            true,
        )
    }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_recalloc_aligned(
    p: *mut u8,
    count: usize,
    size: usize,
    alignment: usize,
) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { resize(p, mi_core::checked_mul_bytes(count, size), alignment, true) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_reallocn(p: *mut u8, count: usize, size: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe {
        resize(
            p,
            mi_core::checked_mul_bytes(count, size),
            DEFAULT_ALIGN,
            false,
        )
    }
}
#[no_mangle]
pub extern "C" fn mi_malloc_small(size: usize) -> *mut u8 {
    allocate(Some(size), DEFAULT_ALIGN, false)
}
#[no_mangle]
pub extern "C" fn mi_zalloc_small(size: usize) -> *mut u8 {
    allocate(Some(size), DEFAULT_ALIGN, true)
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_reallocf(p: *mut u8, size: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe {
        let q = mi_realloc(p, size);
        if q.is_null() {
            release(p)
        }
        q
    }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_expand(p: *mut u8, size: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe {
        if size <= usable(p) {
            p
        } else {
            ptr::null_mut()
        }
    }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_usable_size(p: *const u8) -> usize {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { usable(p.cast_mut()) }
}
#[no_mangle]
pub extern "C" fn mi_good_size(size: usize) -> usize {
    default_request(size)
        .and_then(mi_core::good_size)
        .unwrap_or(0)
}
#[no_mangle]
pub extern "C" fn mi_collect(force: bool) {
    process::invoke_deferred_free(force);
    tls_collect(force);
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_free(p: *mut u8) {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { release(p) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_free_size(p: *mut u8, _size: usize) {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { release(p) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_free_aligned(p: *mut u8, _alignment: usize) {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { release(p) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_free_size_aligned(p: *mut u8, _size: usize, _alignment: usize) {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { release(p) }
}
use core::ffi::{c_char, c_int, c_long, c_void};

pub(crate) fn allocate_tls_at(n: Option<usize>, a: usize, offset: usize, zero: bool) -> *mut u8 {
    let Some(size) = n else {
        return ptr::null_mut();
    };
    if Layout::from_size_align(size.max(1), a).is_err() {
        return ptr::null_mut();
    }
    if offset.is_multiple_of(a) {
        return allocate_tls(n, a, zero);
    }
    let p = tls_alloc_aligned_at(size.max(1), a, offset % a);
    if zero && !p.is_null() {
        // SAFETY: mi_core::align_up bounds the fresh mapping including its usable tail.
        unsafe { p.write_bytes(0, usable(p)) }
    }
    p
}

fn allocate_at(n: Option<usize>, a: usize, offset: usize, zero: bool) -> *mut u8 {
    let h = heaps::active_custom_heap();
    if !h.is_null() {
        // SAFETY: active_custom_heap returns a live custom heap handle or null.
        return unsafe { heaps::alloc_on_heap(h, n, a, offset, zero) };
    }
    allocate_tls_at(n, a, offset, zero)
}

unsafe fn resize_at(p: *mut u8, n: Option<usize>, a: usize, offset: usize, zero: bool) -> *mut u8 {
    if a.is_power_of_two() && offset.is_multiple_of(a) {
        // SAFETY: same live source contract as resize, with equivalent alignment.
        return unsafe { resize(p, n, a, zero) };
    }
    let Some(size) = n else {
        return ptr::null_mut();
    };
    let q = allocate_at(n, a, offset, zero || size == 0);
    if !q.is_null() && !p.is_null() {
        // SAFETY: mi_core::page_map_l1_index resolves the live source. Copy only the common extent.
        unsafe {
            ptr::copy_nonoverlapping(p, q, size.min(usable(p)));
            release(p)
        }
    }
    q
}
#[no_mangle]
pub extern "C" fn mi_malloc_aligned_at(size: usize, alignment: usize, offset: usize) -> *mut u8 {
    allocate_at(Some(size), alignment, offset, false)
}
#[no_mangle]
pub extern "C" fn mi_zalloc_aligned_at(size: usize, alignment: usize, offset: usize) -> *mut u8 {
    allocate_at(Some(size), alignment, offset, true)
}
#[no_mangle]
pub extern "C" fn mi_calloc_aligned_at(
    count: usize,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    allocate_at(count.checked_mul(size), alignment, offset, true)
}
/// # Safety
/// Pass null or an exclusively owned live vzalloc block. Zero-extending calls require zero-initialized storage.
#[no_mangle]
pub unsafe extern "C" fn mi_realloc_aligned_at(
    p: *mut u8,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees the live source contract of resize_at.
    unsafe { resize_at(p, Some(size), alignment, offset, false) }
}
/// # Safety
/// Pass null or an exclusively owned live vzalloc block. Zero-extending calls require zero-initialized storage.
#[no_mangle]
pub unsafe extern "C" fn mi_rezalloc_aligned_at(
    p: *mut u8,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees the live source contract of resize_at.
    unsafe { resize_at(p, Some(size), alignment, offset, true) }
}
/// # Safety
/// Pass null or an exclusively owned live vzalloc block. Zero-extending calls require zero-initialized storage.
#[no_mangle]
pub unsafe extern "C" fn mi_recalloc_aligned_at(
    p: *mut u8,
    count: usize,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees the live source contract of resize_at.
    unsafe { resize_at(p, count.checked_mul(size), alignment, offset, true) }
}

/// # Safety
/// The input must be null or readable up to the first NUL or `n` bytes.
#[no_mangle]
pub unsafe extern "C" fn mi_strndup(s: *const c_char, n: usize) -> *mut c_char {
    if s.is_null() {
        return ptr::null_mut();
    }
    let mut len = 0;
    // SAFETY: the caller provides the readable prefix. Short circuit before reading `n`.
    unsafe {
        while len < n && *s.add(len) != 0 {
            len += 1
        }
    }
    let q = allocate(len.checked_add(1), DEFAULT_ALIGN, false).cast::<c_char>();
    if !q.is_null() {
        // SAFETY: mi_core::align_up reserves the prefix plus its terminator in a disjoint block.
        unsafe {
            ptr::copy_nonoverlapping(s, q, len);
            *q.add(len) = 0
        }
    }
    q
}

/// # Safety
/// The input must be null or a readable NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn mi_strdup(s: *const c_char) -> *mut c_char {
    // SAFETY: the terminator bounds the scan.
    unsafe { mi_strndup(s, usize::MAX) }
}

#[no_mangle]
pub extern "C" fn mi_version() -> c_int {
    373
}
#[no_mangle]
pub extern "C" fn mi_is_in_heap_region(p: *const u8) -> bool {
    !p.is_null()
        && (tls_in_heap_region(p.addr())
            || (explicit::has_regions() && explicit::contains_address(p.addr())))
}
#[no_mangle]
pub extern "C" fn mi_stats_merge() {
    let _ = global_detailed_stats();
}
pub(crate) type Output = extern "C" fn(*const c_char, *mut c_void);
struct Report(Option<Output>, *mut c_void);
impl core::fmt::Write for Report {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        process::write_output(self.0, self.1, s);
        Ok(())
    }
}
#[no_mangle]
pub extern "C" fn mi_stats_print_out(out: Option<Output>, arg: *mut c_void) {
    let _ = global_detailed_stats().format_report(&mut Report(out, arg));
}
#[no_mangle]
pub extern "C" fn mi_thread_stats_print_out(out: Option<Output>, arg: *mut c_void) {
    let _ = global_detailed_stats().format_report(&mut Report(out, arg));
}
#[no_mangle]
pub extern "C" fn mi_stats_print(_: *mut c_void) {
    mi_stats_print_out(None, ptr::null_mut())
}

/// # Safety
/// Input must be a readable C string. A non-null destination must be disjoint
/// and writable for PATH_MAX bytes on Unix or _MAX_PATH bytes on Windows.
pub(crate) unsafe fn realpath_with<F>(
    path: *const c_char,
    resolved: *mut c_char,
    dup: F,
) -> *mut c_char
where
    F: FnOnce(*const c_char) -> *mut c_char,
{
    if path.is_null() {
        return ptr::null_mut();
    }
    #[cfg(windows)]
    {
        const LIMIT: usize = 260;
        let mut buf = [0 as c_char; LIMIT];
        let dest = if resolved.is_null() {
            buf.as_mut_ptr()
        } else {
            resolved
        };
        unsafe extern "C" {
            fn _fullpath(dest: *mut c_char, path: *const c_char, size: usize) -> *mut c_char;
        }
        // SAFETY: both possible destinations meet the platform bound. On success
        // the terminated stack result is copied into allocated storage if resolved is null.
        let result = unsafe { _fullpath(dest, path, LIMIT) };
        if resolved.is_null() {
            if result.is_null() {
                ptr::null_mut()
            } else {
                dup(result)
            }
        } else {
            result
        }
    }
    #[cfg(all(unix, not(windows)))]
    {
        const LIMIT: usize = 4096;
        let mut buf = [0 as c_char; LIMIT];
        let dest = if resolved.is_null() {
            buf.as_mut_ptr()
        } else {
            resolved
        };
        unsafe extern "C" {
            fn realpath(path: *const c_char, dest: *mut c_char) -> *mut c_char;
        }
        // SAFETY: both possible destinations meet the platform bound. On success
        // the terminated stack result is copied into allocated storage if resolved is null.
        let result = unsafe { realpath(path, dest) };
        if resolved.is_null() {
            if result.is_null() {
                ptr::null_mut()
            } else {
                dup(result)
            }
        } else {
            result
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (resolved, dup);
        ptr::null_mut()
    }
}

/// # Safety
/// Input must be a readable C string. A non-null destination must be disjoint
/// and writable for PATH_MAX bytes on Unix or _MAX_PATH bytes on Windows.
#[no_mangle]
pub unsafe extern "C" fn mi_realpath(path: *const c_char, resolved: *mut c_char) -> *mut c_char {
    // SAFETY: caller guarantees path and resolved meet realpath_with requirements.
    unsafe { realpath_with(path, resolved, |s| mi_strdup(s)) }
}

mod heaps;
mod options;
#[cfg(all(feature = "override", unix))]
mod override_abi;
#[cfg(all(feature = "override", windows))]
mod win_redirect;
mod process;
mod stats_abi;
use mi_alloc::explicit;

#[inline(always)]
pub(crate) unsafe fn usable(p: *mut u8) -> usize {
    if explicit::has_allocations() {
        // SAFETY: lookup pins arena_gap headers, otherwise the caller pins a live TLS block or null.
        if let Some((n, _)) = unsafe { explicit::lookup(p, false) } {
            return n;
        }
    }
    // SAFETY: caller pins a live TLS block or null.
    unsafe { tls_usable_size(p) }
}
#[inline(always)]
pub(crate) unsafe fn release(p: *mut u8) {
    if explicit::has_allocations() {
        // SAFETY: exclusive ownership permits unlinking the arena_gap header or freeing the TLS block.
        if unsafe { explicit::lookup(p, true) }.is_some() {
            return;
        }
    }
    // SAFETY: caller pins a live TLS block or null.
    unsafe { tls_dealloc(p) }
}
#[no_mangle]
pub extern "C" fn mi_stats_reset() {
    reset_global_stats()
}
#[no_mangle]
pub extern "C" fn mi_check_owned(p: *const u8) -> bool {
    mi_is_in_heap_region(p)
}
static REDIRECTED: AtomicBool = AtomicBool::new(false);

#[no_mangle]
pub extern "C" fn _mi_set_redirected() {
    REDIRECTED.store(true, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn mi_is_redirected() -> bool {
    if REDIRECTED.load(Ordering::Acquire) {
        return true;
    }
    #[cfg(any(unix, windows))]
    {
        unsafe extern "C" {
            fn malloc(size: usize) -> *mut c_void;
            fn free(p: *mut c_void);
        }
        // SAFETY: probing standard `malloc(16)`/`free` checks if global malloc is redirected to vzalloc.
        unsafe {
            let p = malloc(16);
            let ours = mi_is_in_heap_region(p.cast());
            free(p);
            if ours {
                REDIRECTED.store(true, Ordering::Release);
                return true;
            }
        }
    }
    false
}
#[no_mangle]
pub extern "C" fn mi_collect_reduce(target_thread_owned: usize) {
    let _ = tls_collect_reduce(target_thread_owned);
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_cfree(p: *mut u8) {
    if mi_check_owned(p) {
        // SAFETY: mi_check_owned confirmed p is in a heap region and caller owns it.
        unsafe { release(p) }
    }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi__expand(p: *mut u8, newsize: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { mi_expand(p, newsize) }
}
/// # Safety
/// Pass null or a live block from this library.
#[no_mangle]
pub unsafe extern "C" fn mi_malloc_size(p: *const u8) -> usize {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { mi_usable_size(p) }
}
/// # Safety
/// Pass null or a live block from this library.
#[no_mangle]
pub unsafe extern "C" fn mi_malloc_usable_size(p: *const u8) -> usize {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { mi_usable_size(p) }
}
#[no_mangle]
pub extern "C" fn mi_malloc_good_size(size: usize) -> usize {
    mi_good_size(size)
}
/// # Safety
/// If `out` is non-null, it must point to a writable `*mut u8`.
#[no_mangle]
pub unsafe extern "C" fn mi_posix_memalign(
    out: *mut *mut u8,
    alignment: usize,
    size: usize,
) -> c_int {
    if out.is_null() || !alignment.is_power_of_two() || alignment < size_of::<*mut u8>() {
        return 22;
    }
    let p = mi_malloc_aligned(size, alignment);
    if p.is_null() {
        return 12;
    }
    // SAFETY: caller guarantees `out` is non-null and writable for one pointer.
    unsafe { out.write(p) };
    0
}
#[no_mangle]
pub extern "C" fn mi_memalign(alignment: usize, size: usize) -> *mut u8 {
    mi_malloc_aligned(size, alignment)
}
#[no_mangle]
pub extern "C" fn mi_aligned_alloc(alignment: usize, size: usize) -> *mut u8 {
    if !alignment.is_power_of_two() || !size.is_multiple_of(alignment) {
        return ptr::null_mut();
    }
    mi_malloc_aligned(size, alignment)
}
#[no_mangle]
pub extern "C" fn mi_valloc(size: usize) -> *mut u8 {
    mi_malloc_aligned(size, tls_os_page_size())
}
#[no_mangle]
pub extern "C" fn mi_pvalloc(size: usize) -> *mut u8 {
    let page = tls_os_page_size();
    let Some(rounded) = mi_core::align_up(size.max(1), page) else {
        return ptr::null_mut();
    };
    mi_malloc_aligned(rounded, page)
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_reallocarray(p: *mut u8, count: usize, size: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { mi_reallocn(p, count, size) }
}
/// # Safety
/// `p_ptr` must be null or point to a writable `*mut u8` holding null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_reallocarr(p_ptr: *mut *mut u8, count: usize, size: usize) -> c_int {
    if p_ptr.is_null() {
        return 22;
    }
    if mi_core::checked_mul_bytes(count, size).is_none() {
        return 75;
    }
    // SAFETY: caller guarantees `p_ptr` is non-null, readable, and writable, and `*p_ptr` is valid for `mi_reallocn`.
    unsafe {
        let q = mi_reallocn(*p_ptr, count, size);
        if q.is_null() {
            return 12;
        }
        p_ptr.write(q);
    }
    0
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_aligned_recalloc(
    p: *mut u8,
    count: usize,
    size: usize,
    alignment: usize,
) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { mi_recalloc_aligned(p, count, size, alignment) }
}
/// # Safety
/// Pass null or an exclusively owned live vzalloc block. Zero-extending calls require zero-initialized storage.
#[no_mangle]
pub unsafe extern "C" fn mi_aligned_offset_recalloc(
    p: *mut u8,
    count: usize,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees the live source contract of mi_recalloc_aligned_at.
    unsafe { mi_recalloc_aligned_at(p, count, size, alignment, offset) }
}
/// # Safety
/// The input must be null or a readable NUL-terminated UTF-16 string.
#[no_mangle]
pub unsafe extern "C" fn mi_wcsdup(s: *const u16) -> *mut u16 {
    if s.is_null() {
        return ptr::null_mut();
    }
    let mut len = 0usize;
    // SAFETY: caller guarantees `s` is NUL-terminated and readable up to the terminator.
    unsafe {
        while *s.add(len) != 0 {
            len += 1;
        }
    }
    let bytes = len.checked_add(1).and_then(|n| n.checked_mul(2));
    let q = allocate(bytes, DEFAULT_ALIGN, false).cast::<u16>();
    if !q.is_null() {
        // SAFETY: `q` has space for `len + 1` `u16` elements and is disjoint from `s`.
        unsafe {
            ptr::copy_nonoverlapping(s, q, len + 1);
        }
    }
    q
}
/// # Safety
/// The input must be null or a readable NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn mi_mbsdup(s: *const u8) -> *mut u8 {
    // SAFETY: caller guarantees `s` is null or a readable NUL-terminated string.
    unsafe { mi_strdup(s.cast::<c_char>()).cast::<u8>() }
}
/// # Safety
/// `buf` must be writable if non-null, `size` must be writable if non-null, and `name` must be a readable C string if non-null.
#[no_mangle]
pub unsafe extern "C" fn mi_dupenv_s(
    buf: *mut *mut c_char,
    size: *mut usize,
    name: *const c_char,
) -> c_int {
    if !buf.is_null() {
        // SAFETY: caller guarantees `buf` is writable.
        unsafe { buf.write(ptr::null_mut()) };
    }
    if !size.is_null() {
        // SAFETY: caller guarantees `size` is writable.
        unsafe { size.write(0) };
    }
    if buf.is_null() || name.is_null() {
        process::report_error(22);
        return 22;
    }
    unsafe extern "C" {
        fn getenv(name: *const c_char) -> *const c_char;
    }
    // SAFETY: `name` is a readable C string per caller contract.
    let val = unsafe { getenv(name) };
    if val.is_null() {
        return 0;
    }
    // SAFETY: `getenv` returns a readable NUL-terminated C string.
    let dup = unsafe { mi_strdup(val) };
    if dup.is_null() {
        return 12;
    }
    let mut len = 0usize;
    // SAFETY: `dup` is NUL-terminated.
    unsafe {
        while *dup.add(len) != 0 {
            len += 1;
        }
        buf.write(dup);
        if !size.is_null() {
            size.write(len + 1);
        }
    }
    0
}
/// # Safety
/// `buf` must be writable if non-null, `size` must be writable if non-null, and `name` must be a readable NUL-terminated UTF-16 string if non-null.
#[no_mangle]
pub unsafe extern "C" fn mi_wdupenv_s(
    buf: *mut *mut u16,
    size: *mut usize,
    name: *const u16,
) -> c_int {
    if !buf.is_null() {
        // SAFETY: caller guarantees `buf` is writable.
        unsafe { buf.write(ptr::null_mut()) };
    }
    if !size.is_null() {
        // SAFETY: caller guarantees `size` is writable.
        unsafe { size.write(0) };
    }
    if buf.is_null() || name.is_null() {
        process::report_error(22);
        return 22;
    }
    #[cfg(windows)]
    {
        unsafe extern "C" {
            fn _wgetenv(name: *const u16) -> *const u16;
        }
        // SAFETY: `name` is a readable NUL-terminated UTF-16 string per caller contract.
        let val = unsafe { _wgetenv(name) };
        if val.is_null() {
            return 0;
        }
        // SAFETY: `_wgetenv` returns a readable NUL-terminated UTF-16 string.
        let dup = unsafe { mi_wcsdup(val) };
        if dup.is_null() {
            return 12;
        }
        let mut len = 0usize;
        // SAFETY: `dup` is NUL-terminated.
        unsafe {
            while *dup.add(len) != 0 {
                len += 1;
            }
            buf.write(dup);
            if !size.is_null() {
                size.write(len + 1);
            }
        }
        0
    }
    #[cfg(not(windows))]
    {
        let mut name_len = 0usize;
        // SAFETY: `name` is a readable NUL-terminated UTF-16 string per caller contract.
        let name_slice = unsafe {
            while *name.add(name_len) != 0 {
                name_len += 1;
            }
            core::slice::from_raw_parts(name, name_len)
        };
        let Ok(key) = std::string::String::from_utf16(name_slice) else {
            return 0;
        };
        let Some(val) = std::env::var_os(&key) else {
            return 0;
        };
        let val_str = val.to_string_lossy();
        let count = val_str.encode_utf16().count();
        let bytes = count.checked_add(1).and_then(|n| n.checked_mul(2));
        let dup = allocate(bytes, DEFAULT_ALIGN, false).cast::<u16>();
        if dup.is_null() {
            return 12;
        }
        for (i, unit) in val_str.encode_utf16().chain(core::iter::once(0)).enumerate() {
            // SAFETY: `dup` is exclusively owned and has space for `count + 1` `u16` elements.
            unsafe { dup.add(i).write(unit) };
        }
        // SAFETY: caller guarantees `buf` (and `size` if non-null) are writable.
        unsafe {
            buf.write(dup);
            if !size.is_null() {
                size.write(count + 1);
            }
        }
        0
    }
}
#[no_mangle]
pub extern "C" fn mi_new(size: usize) -> *mut u8 {
    mi_malloc(size)
}
#[no_mangle]
pub extern "C" fn mi_new_aligned(size: usize, alignment: usize) -> *mut u8 {
    mi_malloc_aligned(size, alignment)
}
#[no_mangle]
pub extern "C" fn mi_new_nothrow(size: usize) -> *mut u8 {
    mi_malloc(size)
}
#[no_mangle]
pub extern "C" fn mi_new_aligned_nothrow(size: usize, alignment: usize) -> *mut u8 {
    mi_malloc_aligned(size, alignment)
}
#[no_mangle]
pub extern "C" fn mi_new_n(count: usize, size: usize) -> *mut u8 {
    mi_mallocn(count, size)
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_new_realloc(p: *mut u8, newsize: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { mi_realloc(p, newsize) }
}
/// # Safety
/// Pass null or a live block from this library, exclusively owned for mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_new_reallocn(p: *mut u8, count: usize, size: usize) -> *mut u8 {
    // SAFETY: caller preserves the mi_core::page_map_l1_index live allocation invariant.
    unsafe { mi_reallocn(p, count, size) }
}
