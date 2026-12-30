//! C callers own handle lifetimes. Only free may race with owner allocation.
use super::*;
use core::cell::Cell;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};
use explicit::Handle;
use mi_alloc::tls::NativeTheap;
use std::fmt::Write as _;

const TINY_ARENA_BASE: c_int = 1000;
static TINY_DEFAULT_ACTIVE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    #[allow(
        clippy::missing_const_for_thread_local,
        reason = "Cell<*mut Handle> uses const ptr::null_mut() initializer"
    )]
    static DEFAULT_TINY_HEAP: Cell<*mut Handle> = const { Cell::new(ptr::null_mut()) };
}

#[inline]
fn set_tiny_default(next: *mut Handle) {
    let prev = DEFAULT_TINY_HEAP.with(|c| c.replace(next));
    if prev.is_null() && !next.is_null() {
        TINY_DEFAULT_ACTIVE.fetch_add(1, Ordering::Relaxed);
    } else if !prev.is_null() && next.is_null() {
        TINY_DEFAULT_ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

#[inline]
fn clear_tiny_default_if(h: *mut Handle) {
    if TINY_DEFAULT_ACTIVE.load(Ordering::Relaxed) == 0 {
        return;
    }
    DEFAULT_TINY_HEAP.with(|cell| {
        if cell.get() == h {
            cell.set(ptr::null_mut());
            TINY_DEFAULT_ACTIVE.fetch_sub(1, Ordering::Relaxed);
        }
    });
}

#[repr(C)]
pub(crate) struct Area {
    pub(crate) blocks: *mut u8,
    pub(crate) reserved: usize,
    pub(crate) committed: usize,
    pub(crate) used: usize,
    pub(crate) block_size: usize,
    pub(crate) full_block_size: usize,
    pub(crate) heap_tag: c_int,
}

pub(crate) type Visit =
    extern "C" fn(*const Handle, *const Area, *mut u8, usize, *mut c_void) -> bool;

#[inline(always)]
pub(crate) fn active_custom_heap() -> *mut Handle {
    if TINY_DEFAULT_ACTIVE.load(Ordering::Relaxed) == 0 {
        return ptr::null_mut();
    }
    DEFAULT_TINY_HEAP.with(Cell::get)
}

#[inline]
fn is_tiny_heap(h: *mut Handle) -> bool {
    explicit::is_tiny_handle(h)
}

/// # Safety
/// `h` must be null or point to a live `Handle` or native `Theap`.
pub(crate) unsafe fn alloc_on_heap(
    h: *mut Handle,
    size: Option<usize>,
    align: usize,
    offset: usize,
    zero: bool,
) -> *mut u8 {
    if h.is_null() {
        return if offset == 0 {
            allocate_tls(size, align, zero)
        } else {
            allocate_tls_at(size, align, offset, zero)
        };
    }
    let Some(n) = size else {
        return ptr::null_mut();
    };
    if Layout::from_size_align(n.max(1), align).is_err() {
        return ptr::null_mut();
    }
    if is_tiny_heap(h) {
        // SAFETY: `h` is a live `explicit::Handle` and `align` is validated by `Layout`.
        return unsafe {
            explicit::allocate_at(
                h,
                n,
                align,
                offset,
                zero,
                crate::process::current_subproc_id(),
            )
        };
    }
    // SAFETY: `h` is a live native `NativeTheap` owned by the calling thread.
    let theap = unsafe { &mut *h.cast::<NativeTheap>() };
    if offset != 0 && !offset.is_multiple_of(align) {
        let p = theap.alloc_aligned_at(n, align, offset);
        if zero && !p.is_null() {
            // SAFETY: `p` is a live allocation from `theap`.
            let u = unsafe { usable(p) };
            // SAFETY: `p` has `u` writable bytes.
            unsafe { p.write_bytes(0, u) };
        }
        return p;
    }
    if align == DEFAULT_ALIGN && n <= mi_core::SMALL_SIZE_MAX {
        let Some(req) = default_request(n) else {
            return ptr::null_mut();
        };
        if zero {
            theap.alloc_zeroed(req)
        } else {
            theap.alloc(req)
        }
    } else {
        let req = n.max(1);
        let blk = theap.alloc_aligned(req, align);
        if zero && !blk.is_null() {
            // SAFETY: `blk` has at least `req` writable bytes.
            unsafe { blk.write_bytes(0, req) };
        }
        blk
    }
}

/// # Safety
/// `h` must be null or point to a live `Handle` or native `Theap`, and `p` must be null or an
/// exclusively owned live allocation.
pub(crate) unsafe fn resize_on_heap(
    h: *mut Handle,
    p: *mut u8,
    size: Option<usize>,
    align: usize,
    offset: usize,
    zero: bool,
) -> *mut u8 {
    let Some(n) = size else {
        return ptr::null_mut();
    };
    if Layout::from_size_align(n.max(1), align).is_err() {
        return ptr::null_mut();
    }
    // SAFETY: caller pins the live block `p` or passes null.
    let old = unsafe { usable(p) };
    let same_heap = if p.is_null() {
        true
    } else if h.is_null() {
        !explicit::has_allocations()
            || unsafe { explicit::lookup(p, false) }.is_none()
    } else if is_tiny_heap(h) {
        // SAFETY: read-only lookup under the explicit index guard.
        unsafe { explicit::lookup(p, false) }.is_some_and(|(_, owner)| owner == h)
    } else {
        // SAFETY: `h` is a live native `Theap`.
        unsafe { (*h.cast::<NativeTheap>()).check_owned(p) }
    };
    if !p.is_null()
        && n != 0
        && n <= old
        && n >= old / 2
        && same_heap
        && p.addr().wrapping_add(offset).is_multiple_of(align)
    {
        return p;
    }
    // SAFETY: caller guarantees `h` is null or a live heap.
    let q = unsafe { alloc_on_heap(h, size, align, offset, zero || n == 0) };
    if !q.is_null() && !p.is_null() {
        // SAFETY: `p` is a live block of `old` usable bytes and `q` is a disjoint fresh block.
        unsafe {
            ptr::copy_nonoverlapping(p, q, n.min(old));
            release(p);
        }
    }
    q
}

#[no_mangle]
pub extern "C" fn mi_heap_get_backing() -> *mut Handle {
    tls_get_backing_heap().cast()
}

#[no_mangle]
pub extern "C" fn mi_heap_get_default() -> *mut Handle {
    if TINY_DEFAULT_ACTIVE.load(Ordering::Relaxed) != 0 {
        let tiny = DEFAULT_TINY_HEAP.with(Cell::get);
        if !tiny.is_null() {
            return tiny;
        }
    }
    tls_get_default_heap().cast()
}

/// # Safety
/// `heap` must be null or point to a live `Handle` or native `Theap`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_set_default(heap: *mut Handle) -> *mut Handle {
    let prev = mi_heap_get_default();
    if is_tiny_heap(heap) {
        set_tiny_default(heap);
    } else {
        if TINY_DEFAULT_ACTIVE.load(Ordering::Relaxed) != 0 {
            set_tiny_default(ptr::null_mut());
        }
        // SAFETY: caller guarantees `heap` is null or a live native `Theap` owned by this thread.
        unsafe {
            let _ = tls_set_default_heap(heap.cast());
        }
    }
    prev
}

#[no_mangle]
pub extern "C" fn mi_heap_new() -> *mut Handle {
    tls_heap_new_ex(0, true, 0).cast()
}

#[no_mangle]
pub extern "C" fn mi_heap_new_in_arena(id: c_int) -> *mut Handle {
    if id < 0 {
        return ptr::null_mut();
    }
    if id >= TINY_ARENA_BASE {
        return explicit::create_ex((id - TINY_ARENA_BASE) as usize, 0, true);
    }
    tls_heap_new_ex(0, true, id as usize).cast()
}

#[no_mangle]
pub extern "C" fn mi_heap_new_ex(
    heap_tag: c_int,
    allow_destroy: bool,
    arena_id: c_int,
) -> *mut Handle {
    if arena_id < 0 {
        return ptr::null_mut();
    }
    if arena_id >= TINY_ARENA_BASE {
        return explicit::create_ex((arena_id - TINY_ARENA_BASE) as usize, heap_tag, allow_destroy);
    }
    tls_heap_new_ex(heap_tag, allow_destroy, arena_id as usize).cast()
}

/// # Safety
/// Caller transfers ownership of `h`, keeping its blocks live.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_delete(h: *mut Handle) {
    clear_tiny_default_if(h);
    if is_tiny_heap(h) {
        // SAFETY: caller transfers the tiny handle, keeping its blocks live.
        unsafe { explicit::close(h, false) };
    } else {
        // SAFETY: caller transfers the native `Theap`, abandoning its pages.
        unsafe { tls_heap_close(h.cast(), false) };
    }
}

/// # Safety
/// Caller transfers exclusive ownership of `h` and all of its blocks.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_destroy(h: *mut Handle) {
    clear_tiny_default_if(h);
    if is_tiny_heap(h) {
        // SAFETY: caller transfers exclusive ownership of all tiny-handle blocks.
        unsafe { explicit::close(h, true) };
    } else {
        // SAFETY: caller transfers exclusive ownership of the native `Theap` and its blocks.
        unsafe { tls_heap_close(h.cast(), true) };
    }
}

#[no_mangle]
pub extern "C" fn mi_heap_collect(h: *mut Handle, force: bool) {
    crate::process::invoke_deferred_free(force);
    if !h.is_null() && !is_tiny_heap(h) {
        // SAFETY: `h` is a live native `Theap` owned by the calling thread.
        let _ = unsafe { (*h.cast::<NativeTheap>()).collect(force) };
    } else {
        tls_collect(force);
    }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_malloc(h: *mut Handle, size: usize) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { alloc_on_heap(h, Some(size), DEFAULT_ALIGN, 0, false) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_malloc_small(h: *mut Handle, size: usize) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { alloc_on_heap(h, Some(size), DEFAULT_ALIGN, 0, false) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_zalloc(h: *mut Handle, size: usize) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { alloc_on_heap(h, Some(size), DEFAULT_ALIGN, 0, true) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_calloc(
    h: *mut Handle,
    count: usize,
    size: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe {
        alloc_on_heap(
            h,
            mi_core::checked_mul_bytes(count, size),
            DEFAULT_ALIGN,
            0,
            true,
        )
    }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_mallocn(
    h: *mut Handle,
    count: usize,
    size: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe {
        alloc_on_heap(
            h,
            mi_core::checked_mul_bytes(count, size),
            DEFAULT_ALIGN,
            0,
            false,
        )
    }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_realloc(h: *mut Handle, p: *mut u8, size: usize) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe { resize_on_heap(h, p, Some(size), DEFAULT_ALIGN, 0, false) }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_reallocn(
    h: *mut Handle,
    p: *mut u8,
    count: usize,
    size: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe {
        resize_on_heap(
            h,
            p,
            mi_core::checked_mul_bytes(count, size),
            DEFAULT_ALIGN,
            0,
            false,
        )
    }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_reallocf(h: *mut Handle, p: *mut u8, size: usize) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe {
        let q = mi_heap_realloc(h, p, size);
        if q.is_null() {
            release(p);
        }
        q
    }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_rezalloc(h: *mut Handle, p: *mut u8, size: usize) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe { resize_on_heap(h, p, Some(size), DEFAULT_ALIGN, 0, true) }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_recalloc(
    h: *mut Handle,
    p: *mut u8,
    count: usize,
    size: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe {
        resize_on_heap(
            h,
            p,
            mi_core::checked_mul_bytes(count, size),
            DEFAULT_ALIGN,
            0,
            true,
        )
    }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_malloc_aligned(
    h: *mut Handle,
    size: usize,
    alignment: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { alloc_on_heap(h, Some(size), alignment, 0, false) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_malloc_aligned_at(
    h: *mut Handle,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { alloc_on_heap(h, Some(size), alignment, offset, false) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_zalloc_aligned(
    h: *mut Handle,
    size: usize,
    alignment: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { alloc_on_heap(h, Some(size), alignment, 0, true) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_zalloc_aligned_at(
    h: *mut Handle,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { alloc_on_heap(h, Some(size), alignment, offset, true) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_calloc_aligned(
    h: *mut Handle,
    count: usize,
    size: usize,
    alignment: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { alloc_on_heap(h, mi_core::checked_mul_bytes(count, size), alignment, 0, true) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_calloc_aligned_at(
    h: *mut Handle,
    count: usize,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe {
        alloc_on_heap(
            h,
            mi_core::checked_mul_bytes(count, size),
            alignment,
            offset,
            true,
        )
    }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_realloc_aligned(
    h: *mut Handle,
    p: *mut u8,
    size: usize,
    alignment: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe { resize_on_heap(h, p, Some(size), alignment, 0, false) }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_realloc_aligned_at(
    h: *mut Handle,
    p: *mut u8,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe { resize_on_heap(h, p, Some(size), alignment, offset, false) }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_rezalloc_aligned(
    h: *mut Handle,
    p: *mut u8,
    size: usize,
    alignment: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe { resize_on_heap(h, p, Some(size), alignment, 0, true) }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_rezalloc_aligned_at(
    h: *mut Handle,
    p: *mut u8,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe { resize_on_heap(h, p, Some(size), alignment, offset, true) }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_recalloc_aligned(
    h: *mut Handle,
    p: *mut u8,
    count: usize,
    size: usize,
    alignment: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe {
        resize_on_heap(
            h,
            p,
            mi_core::checked_mul_bytes(count, size),
            alignment,
            0,
            true,
        )
    }
}

/// # Safety
/// `h` must be null or a live `Handle`; `p` must be null or an exclusively owned live block.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_recalloc_aligned_at(
    h: *mut Handle,
    p: *mut u8,
    count: usize,
    size: usize,
    alignment: usize,
    offset: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` and `p` satisfy `resize_on_heap`.
    unsafe {
        resize_on_heap(
            h,
            p,
            mi_core::checked_mul_bytes(count, size),
            alignment,
            offset,
            true,
        )
    }
}

/// # Safety
/// `h` must be null or a live `Handle`; `s` must be null or readable up to the first NUL or `n` bytes.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_strndup(
    h: *mut Handle,
    s: *const c_char,
    n: usize,
) -> *mut c_char {
    if s.is_null() {
        return ptr::null_mut();
    }
    let mut len = 0;
    // SAFETY: caller guarantees `s` is readable up to the first NUL or `n` bytes.
    unsafe {
        while len < n && *s.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    let q = unsafe { alloc_on_heap(h, len.checked_add(1), DEFAULT_ALIGN, 0, false) }
        .cast::<c_char>();
    if !q.is_null() {
        // SAFETY: `q` is a fresh disjoint allocation of `len + 1` bytes.
        unsafe {
            ptr::copy_nonoverlapping(s, q, len);
            *q.add(len) = 0;
        }
    }
    q
}

/// # Safety
/// `h` must be null or a live `Handle`; `s` must be null or a readable NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_strdup(h: *mut Handle, s: *const c_char) -> *mut c_char {
    // SAFETY: caller guarantees `h` and NUL-terminated `s`.
    unsafe { mi_heap_strndup(h, s, usize::MAX) }
}

/// # Safety
/// `h` must be null or a live `Handle`; `path` and optional `resolved` must meet `realpath_with`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_realpath(
    h: *mut Handle,
    path: *const c_char,
    resolved: *mut c_char,
) -> *mut c_char {
    // SAFETY: caller guarantees `h`, `path`, and `resolved` meet `realpath_with` and `mi_heap_strdup`.
    unsafe { realpath_with(path, resolved, |p| mi_heap_strdup(h, p)) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_alloc_new(h: *mut Handle, size: usize) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { mi_heap_malloc(h, size) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_alloc_new_n(
    h: *mut Handle,
    count: usize,
    size: usize,
) -> *mut u8 {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { mi_heap_mallocn(h, count, size) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_contains_block(h: *mut Handle, p: *const u8) -> bool {
    if h.is_null() || p.is_null() {
        return false;
    }
    if is_tiny_heap(h) {
        // SAFETY: read-only lookup compares addresses under the explicit index guard.
        return unsafe { explicit::lookup(p.cast_mut(), false) }
            .is_some_and(|(_, owner)| owner == h);
    }
    // SAFETY: `h` is a live native `NativeTheap`.
    unsafe { (*h.cast::<NativeTheap>()).check_owned(p) }
}

/// # Safety
/// `h` must be null or point to a live `Handle`.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_check_owned(h: *mut Handle, p: *const u8) -> bool {
    // SAFETY: caller guarantees `h` is null or a live `Handle`.
    unsafe { mi_heap_contains_block(h, p) }
}

/// # Safety
/// `p` may be any pointer (need not be allocated by vzalloc).
#[no_mangle]
pub unsafe extern "C" fn mi_heap_of(p: *const u8) -> *mut Handle {
    if p.is_null() {
        return ptr::null_mut();
    }
    if explicit::has_allocations() {
        // SAFETY: read-only lookup under explicit index guard.
        if let Some((_, owner)) = unsafe { explicit::lookup(p.cast_mut(), false) } {
            return owner;
        }
    }
    tls_heap_of(p).cast()
}

/// # Safety
/// Caller must keep `h` and all its blocks stable throughout the callbacks.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_visit_blocks(
    h: *mut Handle,
    blocks: bool,
    visitor: Option<Visit>,
    arg: *mut c_void,
) -> bool {
    let Some(f) = visitor else { return false };
    if h.is_null() {
        return false;
    }
    if is_tiny_heap(h) {
        // SAFETY: caller pins `h` as a live `Handle`.
        let tag = unsafe { explicit::heap_tag(h) };
        // SAFETY: the caller pins the heap and arena_gap records across callbacks.
        return unsafe {
            explicit::visit(h, |p, n, full| {
                let area = Area {
                    blocks: p,
                    reserved: n,
                    committed: n,
                    used: 1,
                    block_size: n,
                    full_block_size: full,
                    heap_tag: tag,
                };
                f(h, &area, ptr::null_mut(), n, arg) && (!blocks || f(h, &area, p, n, arg))
            })
        };
    }
    // SAFETY: `h` is a live native `NativeTheap` owned by the calling thread.
    unsafe {
        (*h.cast::<NativeTheap>()).visit_blocks_ex(blocks, |info, blk| {
            let area = Area {
                blocks: info.blocks,
                reserved: info.reserved,
                committed: info.committed,
                used: info.used,
                block_size: info.block_size,
                full_block_size: info.full_block_size,
                heap_tag: info.heap_tag,
            };
            let size = if blk.is_null() { 0 } else { info.block_size };
            f(h, &area, blk, size, arg)
        })
    }
}

/// # Safety
/// `h` must be null or point to a live `Handle` for exclusive mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_guarded_set_sample_rate(
    h: *mut Handle,
    sample_rate: usize,
    seed: usize,
) {
    if h.is_null() {
        return;
    }
    if is_tiny_heap(h) {
        // SAFETY: caller pins `h` as a live `Handle` for exclusive mutation.
        unsafe { explicit::set_guarded_sample_rate(h, sample_rate, seed) };
    } else {
        // SAFETY: caller pins `h` as a live native `Theap` for exclusive mutation.
        unsafe {
            (*h.cast::<NativeTheap>())
                .set_guarded_sample_rate(sample_rate as u64, seed as u64);
        }
    }
}

/// # Safety
/// `h` must be null or point to a live `Handle` for exclusive mutation.
#[no_mangle]
pub unsafe extern "C" fn mi_heap_guarded_set_size_bound(
    h: *mut Handle,
    min: usize,
    max: usize,
) {
    if h.is_null() {
        return;
    }
    if is_tiny_heap(h) {
        // SAFETY: caller pins `h` as a live `Handle` for exclusive mutation.
        unsafe { explicit::set_guarded_size_bound(h, min, max) };
    } else {
        // SAFETY: caller pins `h` as a live native `Theap` for exclusive mutation.
        unsafe {
            (*h.cast::<NativeTheap>()).set_guarded_size_bound(min, max);
        }
    }
}

/// # Safety
/// Caller donates a lifetime-stable region and an optional writable `out` pointer.
#[no_mangle]
pub unsafe extern "C" fn mi_manage_os_memory_ex(
    start: *mut u8,
    size: usize,
    committed: bool,
    _large: bool,
    zero: bool,
    _numa: c_int,
    exclusive: bool,
    out: *mut c_int,
) -> bool {
    if !start.is_null()
        && start.addr().is_multiple_of(mi_core::ARENA_SLICE_SIZE)
        && size >= mi_core::ARENA_SLICE_SIZE
    {
        if let Some(nn) = NonNull::new(start) {
            // SAFETY: Caller donates a slice-aligned region valid for the process lifetime.
            if let Some(id) = unsafe {
                tls_current_subproc().register_external_arena(nn, size, committed, zero, exclusive)
            } {
                if !out.is_null() {
                    // SAFETY: `out` is a writable `c_int` pointer per caller contract.
                    unsafe { out.write(id as c_int) };
                }
                return true;
            }
        }
    }
    // SAFETY: fallback for sub-64KiB or non-64KiB-aligned donated regions.
    unsafe {
        let id = explicit::register(start, size, committed, exclusive);
        if !out.is_null() {
            out.write(id.map_or(0, |v| (v as c_int) + TINY_ARENA_BASE));
        }
        id.is_some()
    }
}

/// # Safety
/// Caller donates a lifetime-stable region for process lifetime.
#[no_mangle]
pub unsafe extern "C" fn mi_manage_os_memory(
    start: *mut u8,
    size: usize,
    committed: bool,
    large: bool,
    zero: bool,
    numa: c_int,
) -> bool {
    // SAFETY: identical arena_gap donation contract without an output.
    unsafe {
        mi_manage_os_memory_ex(
            start,
            size,
            committed,
            large,
            zero,
            numa,
            false,
            ptr::null_mut(),
        )
    }
}

/// # Safety
/// If `size` is non-null, it must be writable for one `usize`.
#[no_mangle]
pub unsafe extern "C" fn mi_arena_area(id: c_int, size: *mut usize) -> *mut u8 {
    let (p, n) = if id >= TINY_ARENA_BASE {
        explicit::region((id - TINY_ARENA_BASE) as usize).unwrap_or((ptr::null_mut(), 0))
    } else if id > 0 {
        tls_current_subproc()
            .arena_area(id as usize)
            .unwrap_or((ptr::null_mut(), 0))
    } else {
        (ptr::null_mut(), 0)
    };
    if !size.is_null() {
        // SAFETY: caller supplies one writable `usize` for the arena_gap region extent.
        unsafe { size.write(n) }
    }
    p
}

#[no_mangle]
pub extern "C" fn mi_arena_contains(id: c_int, p: *const u8) -> bool {
    if p.is_null() {
        return false;
    }
    let mut bytes = 0usize;
    // SAFETY: `&raw mut bytes` is a valid writable `usize` pointer.
    let base = unsafe { mi_arena_area(id, &raw mut bytes) };
    if base.is_null() || bytes == 0 {
        return false;
    }
    let addr = p.addr();
    let start = base.addr();
    addr >= start && addr < start.saturating_add(bytes)
}

/// # Safety
/// If `arena_id` is non-null, it must be writable for one `c_int`.
#[no_mangle]
pub unsafe extern "C" fn mi_reserve_os_memory_ex(
    size: usize,
    commit: bool,
    allow_large: bool,
    exclusive: bool,
    arena_id: *mut c_int,
) -> c_int {
    if size == 0 {
        return 22;
    }
    let Some(id) = tls_current_subproc().reserve_os_arena(size, commit, allow_large, exclusive)
    else {
        return 12;
    };
    if !arena_id.is_null() {
        // SAFETY: caller provides a writable `c_int` pointer for the reserved arena id.
        unsafe { arena_id.write(id as c_int) };
    }
    0
}

#[no_mangle]
pub extern "C" fn mi_reserve_os_memory(size: usize, commit: bool, allow_large: bool) -> c_int {
    // SAFETY: null `arena_id` is not dereferenced.
    unsafe { mi_reserve_os_memory_ex(size, commit, allow_large, false, ptr::null_mut()) }
}

/// # Safety
/// If `arena_id` is non-null, it must be writable for one `c_int`.
#[no_mangle]
pub unsafe extern "C" fn mi_reserve_huge_os_pages_at_ex(
    pages: usize,
    numa: c_int,
    timeout: usize,
    excl: bool,
    arena_id: *mut c_int,
) -> c_int {
    let (id, reserved) = explicit::reserve_huge_os_pages_arena(pages, numa, timeout, excl);
    if !arena_id.is_null() {
        // SAFETY: caller provides a writable `c_int` pointer.
        unsafe { arena_id.write(id.unwrap_or(0) as c_int) };
    }
    if reserved == pages { 0 } else { 12 }
}

#[no_mangle]
pub extern "C" fn mi_reserve_huge_os_pages_at(
    pages: usize,
    numa: c_int,
    timeout: usize,
) -> c_int {
    // SAFETY: null `arena_id` is not dereferenced.
    unsafe { mi_reserve_huge_os_pages_at_ex(pages, numa, timeout, false, ptr::null_mut()) }
}

#[no_mangle]
pub extern "C" fn mi_reserve_huge_os_pages_interleave(
    pages: usize,
    numa_nodes: usize,
    timeout: usize,
) -> c_int {
    if pages == 0 {
        return 0;
    }
    if numa_nodes <= 1 {
        return mi_reserve_huge_os_pages_at(pages, -1, timeout);
    }
    let per_node = timeout / pages;
    for i in 0..pages {
        let node = (i % numa_nodes) as c_int;
        let rc = mi_reserve_huge_os_pages_at(1, node, per_node);
        if rc != 0 {
            return rc;
        }
    }
    0
}

/// # Safety
/// If `pages_reserved` is non-null, it must be writable for one `usize`.
#[no_mangle]
pub unsafe extern "C" fn mi_reserve_huge_os_pages(
    pages: usize,
    max_secs: f64,
    pages_reserved: *mut usize,
) -> c_int {
    let timeout = if max_secs > 0.0 {
        (max_secs * 1000.0) as usize
    } else {
        0
    };
    let (_, reserved) = explicit::reserve_huge_os_pages_arena(pages, -1, timeout, false);
    if !pages_reserved.is_null() {
        // SAFETY: caller provides a writable `usize` pointer.
        unsafe { pages_reserved.write(reserved) };
    }
    if reserved == pages { 0 } else { 12 }
}

#[no_mangle]
pub extern "C" fn mi_arenas_print() {
    let mut out = String::new();
    for (id, base, size, exclusive) in tls_current_subproc()
        .arena_snapshot()
        .into_iter()
        .flatten()
    {
        let _ = writeln!(
            out,
            "arena {id}: base={base:#x} size={size} exclusive={exclusive}"
        );
    }
    for (id, base, size, exclusive) in explicit::arena_snapshot().into_iter().flatten() {
        let ext_id = (id as c_int) + TINY_ARENA_BASE;
        let _ = writeln!(
            out,
            "arena {ext_id}: base={base:#x} size={size} exclusive={exclusive}"
        );
    }
    crate::process::write_default_output(&out);
}

#[no_mangle]
pub extern "C" fn mi_debug_show_arenas() {
    mi_arenas_print();
}
