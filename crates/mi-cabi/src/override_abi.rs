//! Pure-Rust drop-in allocator interposition (`LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`)
//! exporting standard C, POSIX, GNU, and 64-bit Itanium C++ ABI symbols.

use core::ffi::{c_char, c_int, c_long, c_void};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::{
    mi_calloc, mi_collect, mi_free, mi_free_aligned, mi_free_size, mi_free_size_aligned,
    mi_malloc, mi_malloc_aligned, mi_realloc, mi_reallocf, mi_reallocn, mi_strdup, mi_strndup,
    mi_usable_size, DEFAULT_ALIGN,
};

const ENOMEM: c_int = 12;
const EINVAL: c_int = 22;

const SC_PAGESIZE: c_int = if cfg!(any(target_os = "macos", target_os = "ios")) {
    29
} else {
    30
};

static CACHED_PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn set_errno(err: c_int) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        unsafe extern "C" {
            fn __errno_location() -> *mut c_int;
        }
        // SAFETY: `__errno_location()` returns a valid thread-local `errno` pointer on Linux/Android.
        unsafe {
            let loc = __errno_location();
            if !loc.is_null() {
                *loc = err;
            }
        }
    }
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    {
        unsafe extern "C" {
            fn __error() -> *mut c_int;
        }
        // SAFETY: `__error()` returns a valid thread-local `errno` pointer on Darwin/FreeBSD.
        unsafe {
            let loc = __error();
            if !loc.is_null() {
                *loc = err;
            }
        }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd"
    )))]
    {
        let _ = err;
    }
}

#[inline(always)]
fn checked_ptr(p: *mut u8) -> *mut c_void {
    if p.is_null() {
        set_errno(ENOMEM);
    }
    p.cast()
}

#[inline]
fn os_page_size() -> usize {
    let cached = CACHED_PAGE_SIZE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    unsafe extern "C" {
        fn sysconf(name: c_int) -> c_long;
    }
    // SAFETY: `sysconf(_SC_PAGESIZE)` is a thread-safe query taking no pointers.
    let raw = unsafe { sysconf(SC_PAGESIZE) };
    let page = if raw > 0 && (raw as usize).is_power_of_two() {
        raw as usize
    } else {
        4096
    };
    CACHED_PAGE_SIZE.store(page, Ordering::Relaxed);
    page
}

/// # Safety
/// Must be called with a valid C ABI invocation.
#[no_mangle]
pub unsafe extern "C" fn malloc(size: usize) -> *mut c_void {
    checked_ptr(mi_malloc(size))
}

/// # Safety
/// Must be called with a valid C ABI invocation.
#[no_mangle]
pub unsafe extern "C" fn calloc(count: usize, size: usize) -> *mut c_void {
    checked_ptr(mi_calloc(count, size))
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[no_mangle]
pub unsafe extern "C" fn realloc(p: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: caller upholds `mi_realloc` ownership contract.
    checked_ptr(unsafe { mi_realloc(p.cast(), size) })
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[no_mangle]
pub unsafe extern "C" fn reallocarray(
    p: *mut c_void,
    count: usize,
    size: usize,
) -> *mut c_void {
    // SAFETY: caller upholds `mi_reallocn` ownership contract.
    checked_ptr(unsafe { mi_reallocn(p.cast(), count, size) })
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[no_mangle]
pub unsafe extern "C" fn reallocf(p: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: caller upholds `mi_reallocf` ownership contract.
    checked_ptr(unsafe { mi_reallocf(p.cast(), size) })
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[no_mangle]
pub unsafe extern "C" fn free(p: *mut c_void) {
    // SAFETY: caller upholds `mi_free` ownership contract.
    unsafe { mi_free(p.cast()) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[no_mangle]
pub unsafe extern "C" fn cfree(p: *mut c_void) {
    // SAFETY: `cfree` is an alias for `free`.
    unsafe { mi_free(p.cast()) }
}

#[no_mangle]
pub extern "C" fn aligned_alloc(alignment: usize, size: usize) -> *mut c_void {
    if alignment == 0 || !alignment.is_power_of_two() {
        set_errno(EINVAL);
        return ptr::null_mut();
    }
    checked_ptr(mi_malloc_aligned(size, alignment))
}

/// # Safety
/// `out` must be a valid writable pointer to `*mut c_void`.
#[no_mangle]
pub unsafe extern "C" fn posix_memalign(
    out: *mut *mut c_void,
    alignment: usize,
    size: usize,
) -> c_int {
    if out.is_null()
        || alignment < core::mem::size_of::<*mut c_void>()
        || !alignment.is_power_of_two()
    {
        return EINVAL;
    }
    let p = mi_malloc_aligned(size, alignment);
    if p.is_null() {
        return ENOMEM;
    }
    // SAFETY: caller guarantees `out` is non-null and writable for `*mut c_void`.
    unsafe {
        *out = p.cast();
    }
    0
}

#[no_mangle]
pub extern "C" fn memalign(alignment: usize, size: usize) -> *mut c_void {
    if alignment == 0 || !alignment.is_power_of_two() {
        set_errno(EINVAL);
        return ptr::null_mut();
    }
    checked_ptr(mi_malloc_aligned(size, alignment))
}

#[no_mangle]
pub extern "C" fn valloc(size: usize) -> *mut c_void {
    checked_ptr(mi_malloc_aligned(size, os_page_size()))
}

#[no_mangle]
pub extern "C" fn pvalloc(size: usize) -> *mut c_void {
    let page = os_page_size();
    let Some(rounded) = mi_core::align_up(size.max(1), page) else {
        set_errno(ENOMEM);
        return ptr::null_mut();
    };
    checked_ptr(mi_malloc_aligned(rounded, page))
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[no_mangle]
pub unsafe extern "C" fn malloc_usable_size(p: *const c_void) -> usize {
    // SAFETY: caller upholds `mi_usable_size` contract.
    unsafe { mi_usable_size(p.cast()) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[no_mangle]
pub unsafe extern "C" fn malloc_size(p: *const c_void) -> usize {
    // SAFETY: caller upholds `mi_usable_size` contract.
    unsafe { mi_usable_size(p.cast()) }
}

#[cfg(target_os = "linux")]
#[no_mangle]
pub extern "C" fn malloc_trim(_pad: usize) -> c_int {
    mi_collect(true);
    1
}

/// # Safety
/// `s` must be null or a readable NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C" fn strdup(s: *const c_char) -> *mut c_char {
    if s.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `s` is a readable NUL-terminated string.
    let p = unsafe { mi_strdup(s) };
    if p.is_null() {
        set_errno(ENOMEM);
    }
    p
}

/// # Safety
/// `s` must be null or readable up to the first NUL or `n` bytes.
#[no_mangle]
pub unsafe extern "C" fn strndup(s: *const c_char, n: usize) -> *mut c_char {
    if s.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `s` is readable up to NUL or `n` bytes.
    let p = unsafe { mi_strndup(s, n) };
    if p.is_null() {
        set_errno(ENOMEM);
    }
    p
}

#[cfg(target_pointer_width = "64")]
#[inline(always)]
fn cpp_alloc(size: usize, align: usize, nothrow: bool) -> *mut u8 {
    type NewHandlerFn = extern "C" fn();
    type GetNewHandlerFn = unsafe extern "C" fn() -> Option<NewHandlerFn>;

    loop {
        let p = if align == DEFAULT_ALIGN {
            mi_malloc(size)
        } else {
            mi_malloc_aligned(size, align)
        };
        if !p.is_null() {
            return p;
        }
        unsafe extern "C" {
            fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        }
        // SAFETY: `dlsym(RTLD_DEFAULT, ...)` queries C++ runtime `std::get_new_handler` if linked.
        let handler = unsafe {
            let sym = dlsym(ptr::null_mut(), c"_ZSt15get_new_handlerv".as_ptr());
            if sym.is_null() {
                None
            } else {
                let get_handler: GetNewHandlerFn = core::mem::transmute(sym);
                get_handler()
            }
        };
        let Some(f) = handler else {
            if !nothrow {
                // Pure-Rust C ABI cannot unwind a C++ `std::bad_alloc`; abort on OOM.
                std::process::abort();
            }
            return ptr::null_mut();
        };
        f();
    }
}

// ---------------------------------------------------------------------------
// 64-bit Itanium C++ ABI `operator new` / `operator delete` symbols
// ---------------------------------------------------------------------------

#[cfg(target_pointer_width = "64")]
#[export_name = "_Znwm"]
pub extern "C" fn cpp_new(size: usize) -> *mut u8 {
    cpp_alloc(size, DEFAULT_ALIGN, false)
}

#[cfg(target_pointer_width = "64")]
#[export_name = "_ZnwmRKSt9nothrow_t"]
pub extern "C" fn cpp_new_nothrow(size: usize, _nothrow: *const c_void) -> *mut u8 {
    cpp_alloc(size, DEFAULT_ALIGN, true)
}

#[cfg(target_pointer_width = "64")]
#[export_name = "_ZnwmSt11align_val_t"]
pub extern "C" fn cpp_new_aligned(size: usize, align: usize) -> *mut u8 {
    cpp_alloc(size, align, false)
}

#[cfg(target_pointer_width = "64")]
#[export_name = "_ZnwmSt11align_val_tRKSt9nothrow_t"]
pub extern "C" fn cpp_new_aligned_nothrow(
    size: usize,
    align: usize,
    _nothrow: *const c_void,
) -> *mut u8 {
    cpp_alloc(size, align, true)
}

#[cfg(target_pointer_width = "64")]
#[export_name = "_Znam"]
pub extern "C" fn cpp_new_array(size: usize) -> *mut u8 {
    cpp_alloc(size, DEFAULT_ALIGN, false)
}

#[cfg(target_pointer_width = "64")]
#[export_name = "_ZnamRKSt9nothrow_t"]
pub extern "C" fn cpp_new_array_nothrow(size: usize, _nothrow: *const c_void) -> *mut u8 {
    cpp_alloc(size, DEFAULT_ALIGN, true)
}

#[cfg(target_pointer_width = "64")]
#[export_name = "_ZnamSt11align_val_t"]
pub extern "C" fn cpp_new_array_aligned(size: usize, align: usize) -> *mut u8 {
    cpp_alloc(size, align, false)
}

#[cfg(target_pointer_width = "64")]
#[export_name = "_ZnamSt11align_val_tRKSt9nothrow_t"]
pub extern "C" fn cpp_new_array_aligned_nothrow(
    size: usize,
    align: usize,
    _nothrow: *const c_void,
) -> *mut u8 {
    cpp_alloc(size, align, true)
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdlPv"]
pub unsafe extern "C" fn cpp_delete(p: *mut u8) {
    // SAFETY: caller upholds `mi_free` ownership contract.
    unsafe { mi_free(p) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdlPvm"]
pub unsafe extern "C" fn cpp_delete_sized(p: *mut u8, size: usize) {
    // SAFETY: caller upholds `mi_free_size` ownership contract.
    unsafe { mi_free_size(p, size) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdlPvSt11align_val_t"]
pub unsafe extern "C" fn cpp_delete_aligned(p: *mut u8, align: usize) {
    // SAFETY: caller upholds `mi_free_aligned` ownership contract.
    unsafe { mi_free_aligned(p, align) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdlPvmSt11align_val_t"]
pub unsafe extern "C" fn cpp_delete_sized_aligned(p: *mut u8, size: usize, align: usize) {
    // SAFETY: caller upholds `mi_free_size_aligned` ownership contract.
    unsafe { mi_free_size_aligned(p, size, align) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdlPvRKSt9nothrow_t"]
pub unsafe extern "C" fn cpp_delete_nothrow(p: *mut u8, _nothrow: *const c_void) {
    // SAFETY: caller upholds `mi_free` ownership contract.
    unsafe { mi_free(p) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdlPvSt11align_val_tRKSt9nothrow_t"]
pub unsafe extern "C" fn cpp_delete_aligned_nothrow(
    p: *mut u8,
    align: usize,
    _nothrow: *const c_void,
) {
    // SAFETY: caller upholds `mi_free_aligned` ownership contract.
    unsafe { mi_free_aligned(p, align) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdaPv"]
pub unsafe extern "C" fn cpp_delete_array(p: *mut u8) {
    // SAFETY: caller upholds `mi_free` ownership contract.
    unsafe { mi_free(p) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdaPvm"]
pub unsafe extern "C" fn cpp_delete_array_sized(p: *mut u8, size: usize) {
    // SAFETY: caller upholds `mi_free_size` ownership contract.
    unsafe { mi_free_size(p, size) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdaPvSt11align_val_t"]
pub unsafe extern "C" fn cpp_delete_array_aligned(p: *mut u8, align: usize) {
    // SAFETY: caller upholds `mi_free_aligned` ownership contract.
    unsafe { mi_free_aligned(p, align) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdaPvmSt11align_val_t"]
pub unsafe extern "C" fn cpp_delete_array_sized_aligned(p: *mut u8, size: usize, align: usize) {
    // SAFETY: caller upholds `mi_free_size_aligned` ownership contract.
    unsafe { mi_free_size_aligned(p, size, align) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdaPvRKSt9nothrow_t"]
pub unsafe extern "C" fn cpp_delete_array_nothrow(p: *mut u8, _nothrow: *const c_void) {
    // SAFETY: caller upholds `mi_free` ownership contract.
    unsafe { mi_free(p) }
}

/// # Safety
/// `p` must be null or a live allocation owned by this allocator.
#[cfg(target_pointer_width = "64")]
#[export_name = "_ZdaPvSt11align_val_tRKSt9nothrow_t"]
pub unsafe extern "C" fn cpp_delete_array_aligned_nothrow(
    p: *mut u8,
    align: usize,
    _nothrow: *const c_void,
) {
    // SAFETY: caller upholds `mi_free_aligned` ownership contract.
    unsafe { mi_free_aligned(p, align) }
}
