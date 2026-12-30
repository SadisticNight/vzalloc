//! `core::alloc::GlobalAlloc` frontier (`std` feature).

use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

use mi_core::WORD_SIZE;

use crate::tls::{tls_alloc, tls_alloc_aligned, tls_alloc_zeroed, tls_dealloc, tls_usable_size};

/// Global allocator handle implementing [`core::alloc::GlobalAlloc`] on top of `vzalloc` TLS heaps.
#[derive(Copy, Clone, Debug, Default)]
pub struct VzAlloc;

// SAFETY: Every `GlobalAlloc` method delegates to reentrancy-safe `tls_*` operations whose
// pointer provenance, alignment, and lifetime invariants are backed by `mi_core` and `Subproc`.
unsafe impl GlobalAlloc for VzAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = if layout.align() <= WORD_SIZE {
            tls_alloc(layout.size())
        } else {
            tls_alloc_aligned(layout.size(), layout.align())
        };
        check_result(p)
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        // SAFETY: `GlobalAlloc::dealloc` guarantees `ptr` was allocated by `self` and is still live.
        unsafe {
            tls_dealloc(ptr);
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        check_result(tls_alloc_zeroed(layout.size(), layout.align()))
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size == 0 {
            // SAFETY: `ptr` is live and `layout` matches its allocation.
            unsafe {
                self.dealloc(ptr, layout);
            }
            return ptr::null_mut();
        }
        // SAFETY: `ptr` is a live allocation from `self`.
        let usable = unsafe { tls_usable_size(ptr) };
        if new_size <= usable && new_size >= usable / 2 {
            return ptr;
        }
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
            return ptr::null_mut();
        };
        // SAFETY: `new_layout` has valid size and power-of-two alignment.
        let new_ptr = unsafe { self.alloc(new_layout) };
        if new_ptr.is_null() {
            return ptr::null_mut();
        }
        let copy_len = layout.size().min(new_size);
        if copy_len > 0 {
            // SAFETY: `ptr` and `new_ptr` are non-overlapping live allocations of at least `copy_len` bytes.
            unsafe {
                ptr::copy_nonoverlapping(ptr, new_ptr, copy_len);
            }
        }
        // SAFETY: `ptr` is still live and `layout` matches its original allocation.
        unsafe {
            self.dealloc(ptr, layout);
        }
        new_ptr
    }
}

#[inline(always)]
fn check_result(p: *mut u8) -> *mut u8 {
    if p.is_null() && crate::option_is_enabled(crate::MiOption::ShowErrors) {
        use std::io::Write;
        let _ = std::io::stderr().write_all(b"vzalloc: allocation failed\n");
    }
    p
}
