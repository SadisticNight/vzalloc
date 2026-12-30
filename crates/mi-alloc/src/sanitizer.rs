//! Sanitizer and memory-debugger tracking hooks (ASan and Valgrind).
//!
//! Pure-Rust mirror of `mimalloc/track.h`. All hooks compile to zero-cost no-ops unless
//! the `asan` or `valgrind` feature is enabled (and are automatically disabled under Miri).

#[cfg(all(feature = "asan", not(miri)))]
extern "C" {
    fn __asan_poison_memory_region(addr: *const core::ffi::c_void, size: usize);
    fn __asan_unpoison_memory_region(addr: *const core::ffi::c_void, size: usize);
}

#[cfg(all(feature = "valgrind", not(miri)))]
const VG_USERREQ_MALLOCLIKE_BLOCK: usize = 0x1301;
#[cfg(all(feature = "valgrind", not(miri)))]
const VG_USERREQ_FREELIKE_BLOCK: usize = 0x1302;
#[cfg(all(feature = "valgrind", not(miri)))]
const VG_USERREQ_RESIZEINPLACE_BLOCK: usize = 0x130B;
#[cfg(all(feature = "valgrind", not(miri)))]
const VG_USERREQ_MAKE_MEM_NOACCESS: usize = 0x4d43_0000;

#[cfg(all(feature = "valgrind", not(miri)))]
#[inline(always)]
fn valgrind_client_request(default_ret: usize, args: &[usize; 6]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let ret: usize;
        // SAFETY: Executes Valgrind's x86_64 magic NOP sequence (`rol rdi` x4 + `xchg rbx, rbx`),
        // which is a true architectural no-op outside Valgrind and reads `args` under Valgrind.
        unsafe {
            core::arch::asm!(
                "rol rdi, 3",
                "rol rdi, 13",
                "rol rdi, 61",
                "rol rdi, 51",
                "xchg rbx, rbx",
                in("rax") args.as_ptr(),
                inout("rdx") default_ret => ret,
                options(nostack),
            );
        }
        ret
    }

    #[cfg(target_arch = "aarch64")]
    {
        let ret: usize;
        // SAFETY: Executes Valgrind's aarch64 magic NOP sequence (`ror x12` x4 + `orr x10, x10, x10`),
        // which is a true architectural no-op outside Valgrind and reads `args` under Valgrind.
        unsafe {
            core::arch::asm!(
                "ror x12, x12, #3",
                "ror x12, x12, #13",
                "ror x12, x12, #51",
                "ror x12, x12, #61",
                "orr x10, x10, x10",
                in("x4") args.as_ptr(),
                inout("x3") default_ret => ret,
                options(nostack, preserves_flags),
            );
        }
        ret
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = args;
        default_ret
    }
}

/// Marks a newly initialized page region `[ptr, ptr + size)` as inaccessible to sanitizers.
///
/// # Safety
/// `ptr` must point to a valid memory region of at least `size` bytes.
#[inline(always)]
pub unsafe fn track_init_page(ptr: *mut u8, size: usize) {
    #[cfg(all(feature = "asan", not(miri)))]
    // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid memory region.
    unsafe {
        __asan_poison_memory_region(ptr.cast(), size);
    }

    #[cfg(all(feature = "valgrind", not(miri)))]
    {
        valgrind_client_request(
            0,
            &[VG_USERREQ_MAKE_MEM_NOACCESS, ptr.addr(), size, 0, 0, 0],
        );
    }

    #[cfg(not(all(any(feature = "asan", feature = "valgrind"), not(miri))))]
    {
        let _ = (ptr, size);
    }
}

/// Notifies sanitizers of a newly allocated block of `req_size` bytes within `usable_size` bytes.
///
/// # Safety
/// `ptr` must point to a valid allocated block of at least `usable_size` bytes, with
/// `req_size <= usable_size`.
#[inline(always)]
pub unsafe fn track_malloc(ptr: *mut u8, req_size: usize, usable_size: usize, zero: bool) {
    #[cfg(all(feature = "asan", not(miri)))]
    {
        let _ = zero;
        // SAFETY: Caller guarantees `[ptr, ptr + usable_size)` is valid and `req_size <= usable_size`.
        unsafe {
            __asan_unpoison_memory_region(ptr.cast(), req_size);
            if usable_size > req_size {
                __asan_poison_memory_region(ptr.add(req_size).cast(), usable_size - req_size);
            }
        }
    }

    #[cfg(all(feature = "valgrind", not(miri)))]
    {
        valgrind_client_request(
            0,
            &[
                VG_USERREQ_MALLOCLIKE_BLOCK,
                ptr.addr(),
                req_size,
                0,
                usize::from(zero),
                0,
            ],
        );
        if usable_size > req_size {
            valgrind_client_request(
                0,
                &[
                    VG_USERREQ_MAKE_MEM_NOACCESS,
                    ptr.addr().wrapping_add(req_size),
                    usable_size - req_size,
                    0,
                    0,
                    0,
                ],
            );
        }
    }

    #[cfg(not(all(any(feature = "asan", feature = "valgrind"), not(miri))))]
    {
        let _ = (ptr, req_size, usable_size, zero);
    }
}

/// Notifies sanitizers that the block at `ptr` (`usable_size` bytes) has been freed.
///
/// # Safety
/// `ptr` must point to a valid block of at least `usable_size` bytes.
#[inline(always)]
pub unsafe fn track_free(ptr: *mut u8, usable_size: usize) {
    #[cfg(all(feature = "asan", not(miri)))]
    // SAFETY: Caller guarantees `[ptr, ptr + usable_size)` is a valid memory region.
    unsafe {
        __asan_poison_memory_region(ptr.cast(), usable_size);
    }

    #[cfg(all(feature = "valgrind", not(miri)))]
    {
        let _ = usable_size;
        valgrind_client_request(0, &[VG_USERREQ_FREELIKE_BLOCK, ptr.addr(), 0, 0, 0, 0]);
    }

    #[cfg(not(all(any(feature = "asan", feature = "valgrind"), not(miri))))]
    {
        let _ = (ptr, usable_size);
    }
}

/// Notifies sanitizers of an in-place resize of `ptr` from `old_size` to `new_size` within
/// `usable_size` bytes.
///
/// # Safety
/// `ptr` must point to a valid block of at least `usable_size` bytes, with
/// `old_size <= usable_size` and `new_size <= usable_size`.
#[inline(always)]
pub unsafe fn track_resize(ptr: *mut u8, old_size: usize, new_size: usize, usable_size: usize) {
    #[cfg(all(feature = "asan", not(miri)))]
    // SAFETY: Caller guarantees `[ptr, ptr + usable_size)` is valid and `old_size, new_size <= usable_size`.
    unsafe {
        if new_size > old_size {
            __asan_unpoison_memory_region(ptr.add(old_size).cast(), new_size - old_size);
        }
        if usable_size > new_size {
            __asan_poison_memory_region(ptr.add(new_size).cast(), usable_size - new_size);
        }
    }

    #[cfg(all(feature = "valgrind", not(miri)))]
    {
        valgrind_client_request(
            0,
            &[
                VG_USERREQ_RESIZEINPLACE_BLOCK,
                ptr.addr(),
                old_size,
                new_size,
                0,
                0,
            ],
        );
        if usable_size > new_size {
            valgrind_client_request(
                0,
                &[
                    VG_USERREQ_MAKE_MEM_NOACCESS,
                    ptr.addr().wrapping_add(new_size),
                    usable_size - new_size,
                    0,
                    0,
                    0,
                ],
            );
        }
    }

    #[cfg(not(all(any(feature = "asan", feature = "valgrind"), not(miri))))]
    {
        let _ = (ptr, old_size, new_size, usable_size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_lifecycle_smoke() {
        let mut buf = [0u8; 64];
        let ptr = buf.as_mut_ptr();
        // SAFETY: `buf` is a valid 64-byte stack buffer; `track_init_page` marks it before use,
        // `track_malloc`/`track_resize`/`track_free` stay within the 64-byte usable capacity.
        unsafe {
            track_init_page(ptr, buf.len());
            track_malloc(ptr, 16, buf.len(), true);
            track_resize(ptr, 16, 32, buf.len());
            track_resize(ptr, 32, 8, buf.len());
            track_free(ptr, buf.len());
        }
    }
}
