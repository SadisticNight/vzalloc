//! Single-thread `Heap` updated for v3 `Page` and `PageQueue` (`src/alloc/alloc.c`, `free.c`).

use core::ptr;

use mi_core::{BIN_COUNT, BIN_FULL, BIN_HUGE, PAGES_DIRECT, SMALL_SIZE_MAX, WORD_SIZE};
use mi_sys::OsMemory;

use crate::arena::{Arena, DEFAULT_ARENA_SLICES};
use crate::page::{Page, PageInit, PageQueue, PageSpan};
use crate::page_map::PageMap;
use crate::subproc::slices_for_block_size;

const MAX_ARENAS: usize = 32;

/// Snapshot of single-thread [`Heap`] accounting statistics.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HeapStats {
    pub active_arenas: usize,
    pub active_pages: usize,
    pub total_allocs: usize,
    pub total_frees: usize,
}

/// Single-thread v3 allocator heap (`mi_heap_t`).
#[repr(C, align(64))]
pub struct Heap<M: OsMemory> {
    pages_direct: [*mut Page; PAGES_DIRECT],
    pages: [PageQueue; BIN_COUNT],
    arenas: [Option<Arena>; MAX_ARENAS],
    page_map: PageMap,
    os: M,
    active_arenas: usize,
    active_pages: usize,
    total_allocs: usize,
    total_frees: usize,
}

impl<M: OsMemory> Heap<M> {
    /// Creates a new empty [`Heap`] backed by `os`.
    #[must_use]
    pub fn new(os: M) -> Self {
        Self {
            pages_direct: [ptr::null_mut(); PAGES_DIRECT],
            pages: [PageQueue::empty(); BIN_COUNT],
            arenas: [const { None }; MAX_ARENAS],
            page_map: PageMap::new(),
            os,
            active_arenas: 0,
            active_pages: 0,
            total_allocs: 0,
            total_frees: 0,
        }
    }

    /// Returns a shared reference to the underlying [`OsMemory`] backend.
    #[must_use]
    pub fn os(&self) -> &M {
        &self.os
    }

    /// Returns a snapshot of heap accounting counters.
    #[must_use]
    pub fn stats(&self) -> HeapStats {
        HeapStats {
            active_arenas: self.active_arenas,
            active_pages: self.active_pages,
            total_allocs: self.total_allocs,
            total_frees: self.total_frees,
        }
    }

    /// Allocates `size` bytes (fast path `#[inline(always)]`, 0 locks, 0 atomics, 0 syscalls).
    #[inline(always)]
    pub fn alloc(&mut self, size: usize) -> *mut u8 {
        if size <= SMALL_SIZE_MAX {
            if let Some(wsize) = mi_core::direct_page_index(size) {
                let page = self.pages_direct[wsize];
                if !page.is_null() {
                    // SAFETY: `page` is a live `Page` owned by this `Heap` and registered for `wsize`.
                    let p = unsafe { (*page).alloc_fast() };
                    if !p.is_null() {
                        self.total_allocs += 1;
                        return p;
                    }
                }
            }
        }
        self.alloc_generic(size)
    }

    /// Allocates `size` bytes aligned to `align` (`align` must be a non-zero power of two, `<= 4096`).
    pub fn alloc_aligned(&mut self, size: usize, align: usize) -> *mut u8 {
        if align == 0 || !align.is_power_of_two() || align > 4096 {
            return ptr::null_mut();
        }
        if align <= WORD_SIZE {
            return self.alloc(size);
        }
        let base_req = size.max(1);
        let Some(mut req) = mi_core::align_up(base_req, align) else {
            return ptr::null_mut();
        };
        let bin = mi_core::bin_from_size(req);
        if bin >= BIN_HUGE {
            return ptr::null_mut();
        }
        let Some(bsize) = mi_core::block_size_from_bin(bin) else {
            return ptr::null_mut();
        };
        if !bsize.is_multiple_of(align) || (align > 64 && !bsize.is_power_of_two()) {
            let Some(pow2) = req.checked_next_power_of_two() else {
                return ptr::null_mut();
            };
            req = pow2.max(align);
        }
        self.alloc_generic(req)
    }

    /// Frees a pointer previously allocated by this [`Heap`].
    ///
    /// # Safety
    /// `ptr` must be null or a live pointer previously returned by [`Heap::alloc`] /
    /// [`Heap::alloc_aligned`] on this [`Heap`] and not yet freed.
    #[inline(always)]
    pub unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        let page = self.page_map.lookup(ptr.addr() as u64);
        if page.is_null() {
            return;
        }
        // SAFETY: `page` was resolved via `PageMap` for a live allocation belonging to this `Heap`.
        unsafe {
            (*page).free_local(ptr);
            self.total_frees += 1;
            if (*page).is_full {
                self.unfull_page(page);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn alloc_generic(&mut self, size: usize) -> *mut u8 {
        let bin = mi_core::bin_from_size(size);
        if bin >= BIN_HUGE {
            return ptr::null_mut();
        }
        let Some(block_size) = mi_core::block_size_from_bin(bin) else {
            return ptr::null_mut();
        };

        let mut cur = self.pages[bin].first;
        while !cur.is_null() {
            // SAFETY: `cur` is a live `Page` in `self.pages[bin]`.
            let next = unsafe { (*cur).next };
            // SAFETY: `cur` is owned by this single-thread `Heap`.
            let p = unsafe {
                let page = &mut *cur;
                page.collect_free();
                let mut blk = page.alloc_fast();
                if blk.is_null() && page.extend_capacity(64) {
                    blk = page.alloc_fast();
                }
                blk
            };
            if !p.is_null() {
                self.set_direct_page_for_bin(bin, cur);
                self.total_allocs += 1;
                return p;
            }
            // SAFETY: `cur` is currently linked in `self.pages[bin]`.
            unsafe {
                self.pages[bin].remove(cur);
                (*cur).is_full = true;
                self.pages[BIN_FULL].push_front(cur);
            }
            cur = next;
        }

        let Some(new_page) = self.alloc_fresh_page(bin, block_size) else {
            return ptr::null_mut();
        };
        // SAFETY: `new_page` was just initialized with at least 1 free block.
        let blk = unsafe {
            self.pages[bin].push_front(new_page);
            self.set_direct_page_for_bin(bin, new_page);
            (*new_page).alloc_fast()
        };
        if !blk.is_null() {
            self.total_allocs += 1;
        }
        blk
    }

    #[cold]
    #[inline(never)]
    fn alloc_fresh_page(&mut self, bin: usize, block_size: usize) -> Option<*mut Page> {
        let slice_count = slices_for_block_size(block_size)?;
        let page_bytes = mi_core::checked_mul_bytes(slice_count, mi_core::ARENA_SLICE_SIZE)?;

        let mut chosen: Option<(usize, usize, core::ptr::NonNull<u8>, bool)> = None;
        for (idx, slot) in self.arenas.iter_mut().enumerate() {
            if let Some(arena) = slot.as_mut() {
                if arena.free_slices() >= slice_count {
                    if let Some((slice_start, ptr, is_zero)) =
                        arena.alloc_slices(&self.os, slice_count)
                    {
                        chosen = Some((idx, slice_start, ptr, is_zero));
                        break;
                    }
                }
            }
        }

        if chosen.is_none() {
            let empty_idx = self.arenas.iter().position(Option::is_none)?;
            let arena_slices = DEFAULT_ARENA_SLICES.max(slice_count);
            // SAFETY: `self.os` lives as long as `self`, and `Drop` releases every arena.
            let arena = unsafe { Arena::new(&self.os, arena_slices, true) }?;
            let (slice_start, ptr, is_zero) = arena.alloc_slices(&self.os, slice_count)?;
            self.arenas[empty_idx] = Some(arena);
            self.active_arenas += 1;
            chosen = Some((empty_idx, slice_start, ptr, is_zero));
        }

        let (arena_idx, slice_start, page_ptr, is_zero) = chosen?;
        // SAFETY: `page_ptr` is a freshly allocated, 64 KiB-aligned span of `page_bytes` committed bytes.
        let page = unsafe {
            Page::init_in_place(
                page_ptr,
                page_bytes,
                block_size,
                PageInit {
                    bin: bin as u8,
                    span: PageSpan {
                        arena_idx: arena_idx as u16,
                        slice_start: slice_start as u32,
                        slice_count: slice_count as u32,
                    },
                    owner_tid: 0,
                    is_zero_init: is_zero,
                    is_secure: false,
                    secure_level: 0,
                    has_padding: false,
                    keys: [0, 0],
                },
            )
        }?;
        // SAFETY: `self` is single-thread (`&mut self`) and `page_ptr` spans `slice_count` slices.
        let mapped = unsafe {
            self.page_map
                .set_range(&self.os, page_ptr.as_ptr().addr() as u64, slice_count, page.as_ptr())
        };
        if !mapped {
            return None;
        }
        self.active_pages += 1;
        Some(page.as_ptr())
    }

    #[cold]
    #[inline(never)]
    unsafe fn unfull_page(&mut self, page: *mut Page) {
        // SAFETY: `page` is currently linked in `self.pages[BIN_FULL]`.
        unsafe {
            let bin = (*page).bin as usize;
            self.pages[BIN_FULL].remove(page);
            (*page).is_full = false;
            self.pages[bin].push_front(page);
            self.set_direct_page_for_bin(bin, page);
        }
    }

    fn set_direct_page_for_bin(&mut self, bin: usize, page: *mut Page) {
        let Some((start_w, end_w)) = mi_core::direct_page_range_for_bin(bin) else {
            return;
        };
        let mut w = start_w;
        while w <= end_w {
            self.pages_direct[w] = page;
            w += 1;
        }
    }

    #[cfg(test)]
    pub(crate) fn has_direct_page(&self, size: usize) -> bool {
        mi_core::direct_page_index(size).is_some_and(|w| !self.pages_direct[w].is_null())
    }
}

impl<M: OsMemory> Drop for Heap<M> {
    fn drop(&mut self) {
        // SAFETY: `self.os` is the same backend used to allocate all page-map subtables and arenas.
        unsafe {
            self.page_map.release_all(&self.os);
            for slot in &mut self.arenas {
                if let Some(arena) = slot.take() {
                    arena.release(&self.os);
                }
            }
        }
        self.active_arenas = 0;
        self.active_pages = 0;
    }
}
