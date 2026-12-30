//! Thread-local `Theap` (`src/heap/theap.c`): `EMPTY_PAGE` 1-branch fast path, zero-aware alloc,
//! `alloc_aligned_at`, first-class `destroy`/`delete`/`visit_blocks`, and `xthread_free`.

use crate::page::FreeBlock;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use mi_core::{
    BIN_COUNT, BIN_FULL, BIN_HUGE, MAX_BIN_SIZE, PAGES_DIRECT, SMALL_SIZE_MAX, WORD_SIZE,
};
use mi_sys::OsMemory;

use crate::page::{empty_page_ptr, Page, PageQueue};
use crate::subproc::{slices_for_block_size, HeapAreaInfo, Subproc};

/// Security error returned by [`Theap::try_dealloc`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SecurityError {
    DoubleFree,
    InvalidPointer,
    CorruptedCanary,
}

/// Snapshot of per-thread [`Theap`] accounting counters.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TheapStats {
    pub tid: usize,
    pub total_remote_frees: usize,
}

/// Thread-local v3 heap (`mi_theap_t`) backed by a shared [`Subproc`].
#[repr(C, align(64))]
pub struct Theap<'a, M: OsMemory> {
    pages_direct: [*mut Page; PAGES_DIRECT],
    pages: [PageQueue; BIN_COUNT],
    subproc: &'a Subproc<M>,
    tid: usize,
    heap_id: usize,
    heap_tag: i32,
    arena_id: usize,
    allow_destroy: bool,
    in_threadpool: bool,
    guarded_sample_rate: u64,
    guarded_sample_seed: u64,
    guarded_counter: u64,
    guarded_min: usize,
    guarded_max: usize,
    total_remote_frees: usize,
    thread_delayed_free: *mut AtomicPtr<FreeBlock>,
    ticks: u8,
    generic_count: u64,
    normal: crate::StatCounter,
    bins: [crate::StatCounter; BIN_HUGE],
}

impl<'a, M: OsMemory> Theap<'a, M> {
    /// Creates a new thread-local [`Theap`] attached to `subproc`.
    #[must_use]
    pub fn new(subproc: &'a Subproc<M>) -> Self {
        Self::new_ex(subproc, 0, true, 0)
    }

    /// Creates a new [`Theap`] with explicit `heap_tag`, `allow_destroy`, and `arena_id`.
    #[must_use]
    pub fn new_ex(
        subproc: &'a Subproc<M>,
        heap_tag: i32,
        allow_destroy: bool,
        arena_id: usize,
    ) -> Self {
        // Two first-class heaps can coexist on one OS thread and own different queues.
        static NEXT_OWNER: core::sync::atomic::AtomicUsize =
            core::sync::atomic::AtomicUsize::new(1);
        subproc.counters().threads.increase(1);
        let tid = NEXT_OWNER.fetch_add(1, Ordering::Relaxed);
        Self {
            pages_direct: [empty_page_ptr(); PAGES_DIRECT],
            pages: [PageQueue::empty(); BIN_COUNT],
            subproc,
            tid,
            heap_id: tid,
            heap_tag,
            arena_id,
            allow_destroy,
            in_threadpool: false,
            guarded_sample_rate: 0,
            guarded_sample_seed: 0,
            guarded_counter: 0,
            guarded_min: 0,
            guarded_max: 0,
            total_remote_frees: 0,
            thread_delayed_free: ptr::null_mut(),
            ticks: 0,
            generic_count: 0,
            normal: Default::default(),
            bins: [crate::StatCounter::default(); BIN_HUGE],
        }
    }

    #[must_use]
    pub fn heap_tag(&self) -> i32 {
        self.heap_tag
    }

    #[must_use]
    pub fn arena_id(&self) -> usize {
        self.arena_id
    }

    #[must_use]
    pub fn allow_destroy(&self) -> bool {
        self.allow_destroy
    }

    pub fn set_in_threadpool(&mut self, enabled: bool) {
        self.in_threadpool = enabled;
    }

    #[must_use]
    pub fn is_in_threadpool(&self) -> bool {
        self.in_threadpool
    }

    pub fn set_guarded_sample_rate(&mut self, sample_rate: u64, seed: u64) {
        self.guarded_sample_rate = sample_rate;
        self.guarded_sample_seed = seed;
        self.guarded_counter = seed;
    }

    pub fn set_guarded_size_bound(&mut self, min: usize, max: usize) {
        self.guarded_min = min;
        self.guarded_max = max;
    }

    #[inline(always)]
    unsafe fn attach_page_owner(&self, page: *mut Page) {
        // SAFETY: `page` is a live `Page` owned by `self`.
        unsafe {
            (*page)
                .owner_heap_ptr
                .store((self as *const Self).cast_mut().cast(), Ordering::Release);
        }
    }

    #[must_use]
    pub fn subproc(&self) -> &'a Subproc<M> {
        self.subproc
    }

    /// Returns a snapshot of this thread heap's counters.
    #[must_use]
    pub fn stats(&self) -> TheapStats {
        TheapStats {
            tid: self.tid,
            total_remote_frees: self.total_remote_frees,
        }
    }

    /// Publish this heap's normal-block byte deltas. Cross-thread peaks depend on publication order.
    pub fn flush_stats(&mut self) {
        let stats = self.subproc.counters();
        let normal = core::mem::take(&mut self.normal);
        stats.malloc_normal.publish(normal);
        stats.malloc_requested.publish(normal);
        for (dst, src) in stats.malloc_bins.iter().zip(&mut self.bins) {
            dst.publish(core::mem::take(src));
        }
    }

    #[inline(always)]
    fn account(&mut self, bin: usize, amount: i64) {
        self.normal.add(amount);
        self.bins[bin].add(amount);
    }

    #[inline(always)]
    fn needs_slow_alloc(&self) -> bool {
        self.subproc.secure_level() >= 3
            || cfg!(any(
                feature = "debug-full",
                feature = "asan",
                feature = "valgrind",
                feature = "hw-sec"
            ))
    }

    fn record_alloc(&mut self, bin: usize, bytes: usize, size: usize) {
        self.account(bin, bytes as i64);
        self.subproc
            .profiler()
            .record_alloc(bin, bytes, size, self.tid as u64);
    }

    /// Fast-path allocation: 0 locks, 0 atomics, 0 syscalls, 1 branch (`EMPTY_PAGE` sentinel).
    #[inline(always)]
    pub fn alloc(&mut self, size: usize) -> *mut u8 {
        if size <= SMALL_SIZE_MAX {
            if let Some(wsize) = mi_core::direct_page_index(size) {
                // SAFETY: `pages_direct[wsize]` is always either `EMPTY_PAGE` or a live owned `Page`.
                let p = unsafe { Page::pop_direct(self.pages_direct[wsize]).0 };
                if !p.is_null() {
                    let page = self.pages_direct[wsize];
                    // SAFETY: successful pop pins an initialized normal page with bin_from_size metadata.
                    unsafe {
                        self.account((*page).bin as usize, (*page).block_size as i64);
                    }
                    return p;
                }
            }
        }
        self.alloc_generic(size)
    }

    /// Zero-aware fast-path allocation: avoids full `memset(0)` on fresh clean pages.
    #[inline(always)]
    pub fn alloc_zeroed(&mut self, size: usize) -> *mut u8 {
        if size <= SMALL_SIZE_MAX {
            if let Some(wsize) = mi_core::direct_page_index(size) {
                // SAFETY: `pages_direct[wsize]` is always either `EMPTY_PAGE` or a live owned `Page`.
                let (p, is_zero) = unsafe { Page::pop_direct(self.pages_direct[wsize]) };
                if !p.is_null() {
                    if size > 0 {
                        // SAFETY: `p` owns at least `size` writable bytes (`>= WORD_SIZE`).
                        unsafe {
                            if is_zero {
                                p.cast::<usize>().write(0);
                            } else {
                                ptr::write_bytes(p, 0, size);
                            }
                        }
                    }
                    let page = self.pages_direct[wsize];
                    // SAFETY: successful pop pins an initialized normal page with bin_from_size metadata.
                    unsafe {
                        self.account((*page).bin as usize, (*page).block_size as i64);
                    }
                    return p;
                }
            }
        }
        let p = self.alloc_generic(size);
        if !p.is_null() && size > 0 {
            // SAFETY: `p` owns at least `size` writable bytes.
            unsafe {
                ptr::write_bytes(p, 0, size);
            }
        }
        p
    }

    /// Allocates `size` bytes aligned to `align` (`align` non-zero power of two).
    pub fn alloc_aligned(&mut self, size: usize, align: usize) -> *mut u8 {
        if align == 0 || !align.is_power_of_two() {
            return ptr::null_mut();
        }
        if align <= WORD_SIZE {
            return self.alloc(size);
        }
        if align > 4096 || size > MAX_BIN_SIZE {
            if self.arena_id != 0 {
                return ptr::null_mut();
            }
            return self
                .subproc
                .alloc_huge_page_at_ex(size, align, 0, self.tid, self.heap_id, self.heap_tag)
                .inspect(|&p| {
                    // SAFETY: `p` is a live huge block just allocated by `self`.
                    unsafe {
                        let page = self.subproc.lookup_live(p.addr() as u64);
                        if !page.is_null() {
                            self.attach_page_owner(page);
                        }
                    }
                })
                .unwrap_or(ptr::null_mut());
        }
        let base_req = size.max(1);
        let Some(mut req) = mi_core::align_up(base_req, align) else {
            return ptr::null_mut();
        };
        let bin = mi_core::bin_from_size(req);
        if bin >= BIN_HUGE {
            if self.arena_id != 0 {
                return ptr::null_mut();
            }
            return self
                .subproc
                .alloc_huge_page_at_ex(size, align, 0, self.tid, self.heap_id, self.heap_tag)
                .inspect(|&p| {
                    // SAFETY: `p` is a live huge block just allocated by `self`.
                    unsafe {
                        let page = self.subproc.lookup_live(p.addr() as u64);
                        if !page.is_null() {
                            self.attach_page_owner(page);
                        }
                    }
                })
                .unwrap_or(ptr::null_mut());
        }
        let Some(bsize) = mi_core::block_size_from_bin(bin) else {
            return ptr::null_mut();
        };
        if !bsize.is_multiple_of(align) || (align > 64 && !bsize.is_power_of_two()) {
            let Some(pow2) = req.checked_next_power_of_two() else {
                if self.arena_id != 0 {
                    return ptr::null_mut();
                }
                return self
                    .subproc
                    .alloc_huge_page_at_ex(size, align, 0, self.tid, self.heap_id, self.heap_tag)
                    .unwrap_or(ptr::null_mut());
            };
            req = pow2.max(align);
        }
        self.alloc_generic(req)
    }

    /// Allocates `size` bytes such that `(ptr.addr() + offset) % align == 0` (`mi_heap_malloc_aligned_at`).
    pub fn alloc_aligned_at(&mut self, size: usize, align: usize, offset: usize) -> *mut u8 {
        if align == 0 || !align.is_power_of_two() {
            return ptr::null_mut();
        }
        if offset.is_multiple_of(align) {
            return self.alloc_aligned(size, align);
        }
        let req_size = size.max(1);
        if align <= 4096 {
            if let Some(over) = req_size.checked_add(align - 1) {
                if over <= MAX_BIN_SIZE {
                    let raw = self.alloc_generic(over);
                    if !raw.is_null() {
                        // SAFETY: `raw` is a live block just allocated by `self`.
                        let page = unsafe { self.subproc.lookup_live(raw.addr() as u64) };
                        // SAFETY: `page` is live and owned by `self`.
                        if !page.is_null() && unsafe { !(*page).is_huge } {
                            // SAFETY: `page` is owned exclusively by `self`.
                            let usable = unsafe {
                                (*page).has_aligned = true;
                                Page::usable_block_size_raw(page)
                            };
                            if let Some(delta) = mi_core::aligned_at_interior_offset(
                                raw.addr(),
                                usable,
                                req_size,
                                align,
                                offset,
                            ) {
                                // SAFETY: `delta + req_size <= usable` per `aligned_at_interior_offset`.
                                return unsafe { raw.add(delta) };
                            }
                        }
                        // SAFETY: `raw` was just allocated by `self` and could not be used.
                        unsafe { self.dealloc(raw) };
                    } else if self.arena_id != 0 {
                        return ptr::null_mut();
                    }
                }
            }
        }
        if self.arena_id != 0 {
            return ptr::null_mut();
        }
        self.subproc
            .alloc_huge_page_at_ex(size, align, offset, self.tid, self.heap_id, self.heap_tag)
            .inspect(|&p| {
                // SAFETY: `p` is a live huge block just allocated by `self`.
                unsafe {
                    let page = self.subproc.lookup_live(p.addr() as u64);
                    if !page.is_null() {
                        self.attach_page_owner(page);
                    }
                }
            })
            .unwrap_or(ptr::null_mut())
    }

    /// Frees `ptr`: fast local push if owned by this thread, immediate OS release for huge blocks,
    /// or lock-free CAS to `xthread_free`.
    ///
    /// # Safety
    /// `ptr` must be null or a live pointer previously allocated from the same `Subproc`
    /// and not yet freed.
    #[inline(always)]
    pub unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        let raw_addr = if cfg!(feature = "hw-sec") {
            crate::hw_sec::mte_strip_tag(ptr.addr())
        } else {
            ptr.addr()
        };
        // SAFETY: live block pins its page_map_l1_index entry until this free.
        let page = unsafe { self.subproc.lookup_live(raw_addr as u64) };
        if page.is_null() {
            return;
        }
        // SAFETY: `page` was resolved via wait-free `PageMap` for a live allocation in `self.subproc`.
        unsafe {
            if (*page).is_huge {
                if !(*page).subproc_ptr.is_null() {
                    let owner_sub = &*((*page).subproc_ptr.cast::<Subproc<M>>());
                    owner_sub.free_huge_page(page);
                } else {
                    self.subproc.free_huge_page(page);
                }
                return;
            }
            let ptr = if cfg!(feature = "hw-sec") {
                crate::hw_sec::untag_free_block(ptr, Page::usable_block_size_raw(page))
            } else {
                ptr
            };
            let is_owner = (*page).owner_tid.load(Ordering::Relaxed) == self.tid;
            if ((*page).secure_level >= 4 || cfg!(feature = "debug-full"))
                && !Page::in_bounds_raw(page, ptr.addr())
            {
                let _ = self.security_error(SecurityError::InvalidPointer);
                return;
            }
            let ptr = if (*page).has_aligned {
                let Some(base) = Page::block_start_raw(page, ptr.addr()) else {
                    let _ = self.security_error(SecurityError::InvalidPointer);
                    return;
                };
                base
            } else {
                ptr
            };
            if ((*page).secure_level >= 4 || cfg!(feature = "debug-full")) && is_owner {
                let _ = Page::collect_xthread_free_raw(page);
                if (*page).is_block_in_free_lists(ptr) {
                    let _ = self.security_error(SecurityError::DoubleFree);
                    return;
                }
            }
            if !Page::verify_canary_raw(page, ptr) {
                let _ = self.security_error(SecurityError::CorruptedCanary);
                return;
            }
            let usable = Page::usable_block_size_raw(page);
            if cfg!(feature = "debug-full") && usable > 0 {
                ptr::write_bytes(ptr, mi_core::DEBUG_FREED_BYTE, usable);
            }
            crate::sanitizer::track_free(ptr, usable);
            if is_owner {
                self.account((*page).bin as usize, -((*page).block_size as i64));
                Page::free_local_raw(page, ptr);
                if (*page).is_full {
                    self.unfull_page(page);
                }
            } else {
                self.account((*page).bin as usize, -((*page).block_size as i64));
                Page::free_remote_raw(page, ptr);
                self.total_remote_frees += 1;
            }
        }
    }

    #[cold]
    fn security_error(&self, error: SecurityError) -> Result<(), SecurityError> {
        #[cfg(feature = "std")]
        if crate::option_is_enabled(crate::MiOption::ShowErrors)
            && crate::options::try_consume_error_slot()
        {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "vzalloc: {error:?}");
        }
        Err(error)
    }

    /// Validated deallocation returning [`SecurityError`] on invalid pointers or double-frees
    /// when `secure` mode is enabled on the backing [`Subproc`].
    ///
    /// # Safety
    /// If `ptr` is a valid live block from `self.subproc`, it must not be concurrently accessed.
    #[cold]
    #[inline(never)]
    pub unsafe fn try_dealloc(&mut self, ptr: *mut u8) -> Result<(), SecurityError> {
        if ptr.is_null() {
            return Ok(());
        }
        let raw_addr = if cfg!(feature = "hw-sec") {
            crate::hw_sec::mte_strip_tag(ptr.addr())
        } else {
            ptr.addr()
        };
        let page = self.subproc.lookup_page(raw_addr as u64);
        if page.is_null() {
            return self.security_error(SecurityError::InvalidPointer);
        }
        // SAFETY: `page` was resolved via wait-free `PageMap` for a region owned by `self.subproc`.
        unsafe {
            if (*page).is_huge {
                if raw_addr != (*page).start.addr() {
                    return self.security_error(SecurityError::InvalidPointer);
                }
                if !(*page).subproc_ptr.is_null() {
                    let owner_sub = &*((*page).subproc_ptr.cast::<Subproc<M>>());
                    owner_sub.free_huge_page(page);
                } else {
                    self.subproc.free_huge_page(page);
                }
                return Ok(());
            }
            let ptr = if cfg!(feature = "hw-sec") {
                crate::hw_sec::untag_free_block(ptr, Page::usable_block_size_raw(page))
            } else {
                ptr
            };
            if !Page::in_bounds_raw(page, ptr.addr()) {
                return self.security_error(SecurityError::InvalidPointer);
            }
            let ptr = if (*page).has_aligned {
                let Some(base) = Page::block_start_raw(page, ptr.addr()) else {
                    return self.security_error(SecurityError::InvalidPointer);
                };
                base
            } else {
                ptr
            };
            let is_owner = (*page).owner_tid.load(Ordering::Relaxed) == self.tid;
            if is_owner && ((*page).is_secure || cfg!(feature = "debug-full")) {
                let _ = Page::collect_xthread_free_raw(page);
                if (*page).is_block_in_free_lists(ptr) {
                    return self.security_error(SecurityError::DoubleFree);
                }
            }
            if !Page::verify_canary_raw(page, ptr) {
                return self.security_error(SecurityError::CorruptedCanary);
            }
            let usable = Page::usable_block_size_raw(page);
            if cfg!(feature = "debug-full") && usable > 0 {
                ptr::write_bytes(ptr, mi_core::DEBUG_FREED_BYTE, usable);
            }
            crate::sanitizer::track_free(ptr, usable);
            if is_owner {
                self.account((*page).bin as usize, -((*page).block_size as i64));
                Page::free_local_raw(page, ptr);
                if (*page).is_full {
                    self.unfull_page(page);
                }
            } else {
                self.account((*page).bin as usize, -((*page).block_size as i64));
                Page::free_remote_raw(page, ptr);
                self.total_remote_frees += 1;
            }
        }
        Ok(())
    }

    /// Returns `true` if `ptr` belongs to a page owned by this [`Theap`] and is currently live.
    #[must_use]
    pub fn check_owned(&self, ptr: *const u8) -> bool {
        if ptr.is_null() {
            return false;
        }
        let addr = if cfg!(feature = "hw-sec") {
            crate::hw_sec::mte_strip_tag(ptr.addr())
        } else {
            ptr.addr()
        };
        let page = self.subproc.lookup_page(addr as u64);
        if page.is_null() {
            return false;
        }
        // SAFETY: `page` was resolved via `PageMap` for a live mapping in `self.subproc`.
        unsafe {
            if (*page).owner_tid.load(Ordering::Relaxed) != self.tid
                || (*page).owner_heap_id.load(Ordering::Acquire) != self.heap_id
            {
                return false;
            }
            let Some(base) = Page::block_start_raw(page, addr) else {
                return false;
            };
            let _ = Page::collect_xthread_free_raw(page);
            !(*page).is_block_in_free_lists(base)
        }
    }

    /// Drains freed blocks, retires empty pages to the arena, and triggers delayed/forced purge.
    #[cold]
    #[inline(never)]
    pub fn collect(&mut self, force_purge: bool) -> usize {
        self.drain_delayed();
        let mut bin = 1usize;
        while bin < BIN_COUNT {
            let mut cur = self.pages[bin].first;
            while !cur.is_null() {
                // SAFETY: `cur` is a live `Page` in `self.pages[bin]`.
                let next = unsafe { (*cur).next };
                // SAFETY: `cur` is owned by this `Theap`.
                let empty = unsafe {
                    Page::collect_free_raw(cur);
                    (*cur).used == 0
                };
                if empty {
                    // SAFETY: `cur` is unlinked from `self.pages[bin]` and cleared from `pages_direct`
                    // before retiring its slices back to `Subproc`.
                    unsafe {
                        self.pages[bin].remove(cur);
                        self.clear_direct_page(cur);
                        self.subproc.retire_page(cur);
                    }
                }
                cur = next;
            }
            bin += 1;
        }
        self.flush_stats();
        if force_purge {
            self.subproc.collect_abandoned();
        }
        self.subproc.purge(force_purge)
    }

    /// Reduces thread-owned memory toward `target_thread_owned` bytes (`mi_collect_reduce`).
    #[cold]
    #[inline(never)]
    pub fn collect_reduce(&mut self, target_thread_owned: usize) -> usize {
        self.drain_delayed();
        let mut owned_bytes = 0usize;
        let mut bin = 1usize;
        while bin < BIN_COUNT {
            let mut cur = self.pages[bin].first;
            while !cur.is_null() {
                // SAFETY: `cur` is a live `Page` in `self.pages[bin]`.
                let next = unsafe { (*cur).next };
                // SAFETY: `cur` is owned by this `Theap`.
                let (empty, page_bytes) = unsafe {
                    Page::collect_free_raw(cur);
                    (
                        (*cur).used == 0,
                        ((*cur).slice_count as usize).saturating_mul(mi_core::ARENA_SLICE_SIZE),
                    )
                };
                if empty {
                    // SAFETY: `cur` is unlinked before retiring its slices back to `Subproc`.
                    unsafe {
                        self.pages[bin].remove(cur);
                        self.clear_direct_page(cur);
                        self.subproc.retire_page(cur);
                    }
                } else {
                    owned_bytes = owned_bytes.saturating_add(page_bytes);
                }
                cur = next;
            }
            bin += 1;
        }
        self.flush_stats();
        let force = target_thread_owned == 0 || owned_bytes > target_thread_owned;
        self.subproc.purge(force)
    }

    /// Visits all active pages owned by this heap, invoking `visitor(page_start, block_size)`
    /// (`mi_heap_visit_blocks` equivalent). Stops early if `visitor` returns `false`.
    pub fn visit_blocks<F>(&mut self, mut visitor: F) -> usize
    where
        F: FnMut(*mut u8, usize) -> bool,
    {
        let mut visited = 0usize;
        let mut bin = 1usize;
        while bin < BIN_COUNT {
            let mut cur = self.pages[bin].first;
            while !cur.is_null() {
                // SAFETY: `cur` is a live `Page` owned by this `Theap`.
                let (next, start, bsize) =
                    unsafe { ((*cur).next, (*cur).start, (*cur).block_size) };
                visited += 1;
                if !visitor(start, bsize) {
                    return visited;
                }
                cur = next;
            }
            bin += 1;
        }
        visited
    }

    /// Visits all active pages (and optionally their live blocks) owned by this heap
    /// (`mi_heap_visit_blocks` equivalent). Stops early and returns `false` if `visitor` returns `false`.
    pub fn visit_blocks_ex<F>(&mut self, visit_blocks: bool, mut visitor: F) -> bool
    where
        F: FnMut(HeapAreaInfo, *mut u8) -> bool,
    {
        self.drain_delayed();
        let mut bin = 1usize;
        while bin < BIN_COUNT {
            let mut cur = self.pages[bin].first;
            while !cur.is_null() {
                // SAFETY: `cur` is a live `Page` owned by this `Theap`.
                unsafe {
                    let next = (*cur).next;
                    Page::collect_free_raw(cur);
                    if (*cur).used > 0 {
                        let usable = Page::usable_block_size_raw(cur);
                        let area = HeapAreaInfo {
                            blocks: (*cur).start,
                            reserved: ((*cur).reserved as usize).saturating_mul((*cur).block_size),
                            committed: ((*cur).capacity as usize).saturating_mul((*cur).block_size),
                            used: (*cur).used as usize,
                            block_size: usable,
                            full_block_size: (*cur).block_size,
                            heap_tag: (*cur).heap_tag,
                        };
                        if !visitor(area, ptr::null_mut()) {
                            return false;
                        }
                        if visit_blocks {
                            for i in 0..((*cur).capacity as usize) {
                                let blk = (*cur).start.add(i * (*cur).block_size);
                                if !(*cur).is_block_in_free_lists(blk) && !visitor(area, blk) {
                                    return false;
                                }
                            }
                        }
                    }
                    cur = next;
                }
            }
            bin += 1;
        }
        self.subproc
            .visit_huge_pages(self.heap_id, visit_blocks, visitor)
    }

    /// Bulk-destroys this heap by immediately retiring every owned page (`mi_heap_destroy`).
    /// Falls back to `delete()` if `allow_destroy` is `false`.
    ///
    /// # Safety
    /// Caller must ensure no live pointers allocated from this heap are dereferenced afterward.
    pub unsafe fn destroy(mut self) {
        if !self.allow_destroy {
            self.delete();
            return;
        }
        self.close_inbox();
        self.pages_direct.fill(empty_page_ptr());
        let mut bin = 1usize;
        while bin < BIN_COUNT {
            loop {
                let page = self.pages[bin].first;
                if page.is_null() {
                    break;
                }
                // SAFETY: `page` is unlinked and retired immediately per `destroy` contract.
                unsafe {
                    self.pages[bin].remove(page);
                    Page::collect_free_raw(page);
                    self.account(
                        (*page).bin as usize,
                        -(i64::from((*page).used) * (*page).block_size as i64),
                    );
                    self.subproc.retire_page(page);
                }
            }
            bin += 1;
        }
        // SAFETY: `self.heap_id` is exclusively owned for destruction.
        unsafe { self.subproc.destroy_huge_pages(self.heap_id) };
        let _ = self.subproc.purge(true);
    }

    /// Deletes this heap, abandoning live pages to `Subproc` so existing allocations remain valid (`mi_heap_delete`).
    pub fn delete(self) {
        self.subproc.detach_huge_pages(self.heap_id);
        drop(self);
    }

    /// # Safety
    /// The caller must own this live page and its local lists exclusively.
    #[inline(always)]
    unsafe fn alloc_from_owned_page(page: *mut Page) -> *mut u8 {
        // SAFETY: owner-only collection and extension preserve the mi-core
        // PageMeta invariant used <= capacity <= reserved.
        unsafe {
            Page::collect_free_raw(page);
            let mut blk = Page::alloc_fast_raw(page);
            if blk.is_null() && Page::extend_capacity_raw(page, 64) {
                blk = Page::alloc_fast_raw(page);
            }
            blk
        }
    }

    /// # Safety
    /// `page` must be a live `Page` owned by `self`, and `block` must be a freshly popped
    /// block from `page` of `block_size` bytes.
    #[inline]
    unsafe fn finish_alloc(
        &mut self,
        page: *mut Page,
        mut block: *mut u8,
        bin: usize,
        block_size: usize,
        size: usize,
    ) -> *mut u8 {
        // SAFETY: `page` is live and `block` is exclusively owned with `block_size` bytes.
        unsafe {
            let usable = Page::usable_block_size_raw(page);
            if (*page).has_padding {
                Page::write_canary_raw(page, block);
            }
            if cfg!(feature = "debug-full") && usable > 0 {
                ptr::write_bytes(block, mi_core::DEBUG_UNINIT_BYTE, usable);
            }
            crate::sanitizer::track_malloc(block, size, usable, false);
            if cfg!(feature = "hw-sec") {
                block = crate::hw_sec::tag_alloc_block(block, usable);
            }
        }
        self.record_alloc(bin, block_size, size);
        block
    }

    #[inline]
    fn should_sample_guarded_local(&mut self, size: usize) -> bool {
        if self.arena_id != 0 {
            return false;
        }
        if self.guarded_sample_rate > 0 {
            if !mi_core::guarded_size_in_range(size, self.guarded_min, self.guarded_max) {
                return false;
            }
            let count = self.guarded_counter;
            self.guarded_counter = self.guarded_counter.wrapping_add(1);
            return mi_core::sample_guarded_should_trigger(
                mi_core::sample_mix(count),
                self.guarded_sample_rate,
            );
        }
        self.subproc.should_sample_guarded_for_size(size)
    }

    #[cold]
    #[inline(never)]
    fn alloc_generic(&mut self, size: usize) -> *mut u8 {
        self.drain_delayed();
        self.ticks = mi_core::retire_tick(self.ticks);
        if self.ticks == 0 {
            self.ticks = 64;
            self.tick_empty();
        }
        self.generic_count = self.generic_count.wrapping_add(1);
        let period = self.subproc.generic_collect_period();
        if period > 0 && self.generic_count >= period {
            self.generic_count = 0;
            self.collect(false);
        }
        if self.should_sample_guarded_local(size) {
            if let Some(p) = self.subproc.alloc_guarded_page(size, self.tid) {
                return p;
            }
        }
        let effective_size = if self.subproc.secure_level() >= 3 || cfg!(feature = "debug-full") {
            let Some(sz) = size.checked_add(mi_core::PADDING_CANARY_SIZE) else {
                return ptr::null_mut();
            };
            sz
        } else {
            size
        };
        let bin = mi_core::bin_from_size(effective_size);
        if bin >= BIN_HUGE {
            if self.arena_id != 0 {
                return ptr::null_mut();
            }
            return self
                .subproc
                .alloc_huge_page_at_ex(size, WORD_SIZE, 0, self.tid, self.heap_id, self.heap_tag)
                .inspect(|&p| {
                    // SAFETY: `p` is a live huge block just allocated by `self`.
                    unsafe {
                        let page = self.subproc.lookup_live(p.addr() as u64);
                        if !page.is_null() {
                            self.attach_page_owner(page);
                        }
                    }
                })
                .unwrap_or(ptr::null_mut());
        }
        let Some(block_size) = mi_core::block_size_from_bin(bin) else {
            return ptr::null_mut();
        };
        if slices_for_block_size(block_size).is_none() {
            if self.arena_id != 0 {
                return ptr::null_mut();
            }
            return self
                .subproc
                .alloc_huge_page_at_ex(size, WORD_SIZE, 0, self.tid, self.heap_id, self.heap_tag)
                .inspect(|&p| {
                    // SAFETY: `p` is a live huge block just allocated by `self`.
                    unsafe {
                        let page = self.subproc.lookup_live(p.addr() as u64);
                        if !page.is_null() {
                            self.attach_page_owner(page);
                        }
                    }
                })
                .unwrap_or(ptr::null_mut());
        }

        // 1. Scan active pages in `self.pages[bin]`: collect local + remote frees or extend.
        let mut cur = self.pages[bin].first;
        while !cur.is_null() {
            // SAFETY: `cur` is a live `Page` owned by this `Theap`.
            let next = unsafe { (*cur).next };
            // SAFETY: `cur` is exclusively owned by this thread.
            let p = unsafe { Self::alloc_from_owned_page(cur) };
            if !p.is_null() {
                self.set_direct_page_for_bin(bin, cur);
                // SAFETY: `p` was just popped from owned `cur` of `block_size`.
                return unsafe { self.finish_alloc(cur, p, bin, block_size, size) };
            }
            if self.thread_delayed_free.is_null() {
                let os = self.subproc.os();
                // SAFETY: one zeroed OS page covers an aligned WORD_SIZE atomic until close_inbox.
                let Ok(info) = (unsafe { os.alloc_aligned(os.page_size(), os.page_size()) }) else {
                    cur = next;
                    continue;
                };
                self.thread_delayed_free = info.ptr.cast().as_ptr();
            }
            // SAFETY: this owned Active page is linked until arming succeeds.
            if !unsafe { (*cur).arm(self.thread_delayed_free) } {
                continue;
            }
            // SAFETY: `cur` is linked in `self.pages[bin]` and exhausted.
            unsafe {
                self.pages[bin].remove(cur);
                (*cur).is_full = true;
                self.pages[BIN_FULL].push_front(cur);
            }
            cur = next;
        }

        // 3. Reclaim an abandoned page from `Subproc` if available.
        if let Some(reclaimed) = self.subproc.try_reclaim_page_ex(
            bin,
            self.tid,
            self.heap_id,
            self.heap_tag,
            self.arena_id,
        ) {
            // SAFETY: `reclaimed` was popped exclusively for `self.tid`.
            let p = unsafe {
                self.attach_page_owner(reclaimed);
                let blk = Self::alloc_from_owned_page(reclaimed);
                self.pages[bin].push_front(reclaimed);
                self.set_direct_page_for_bin(bin, reclaimed);
                blk
            };
            if !p.is_null() {
                // SAFETY: `p` was just popped from owned `reclaimed` of `block_size`.
                return unsafe { self.finish_alloc(reclaimed, p, bin, block_size, size) };
            }
        }

        // 4. Allocate a fresh page from `Subproc`.
        let Some(new_page) = self.subproc.alloc_fresh_page_ex(
            bin,
            block_size,
            self.tid,
            self.heap_id,
            self.heap_tag,
            self.arena_id,
        ) else {
            return ptr::null_mut();
        };
        // SAFETY: `new_page` was just initialized with at least 1 free block.
        let p = unsafe {
            self.attach_page_owner(new_page);
            self.pages[bin].push_front(new_page);
            self.set_direct_page_for_bin(bin, new_page);
            Page::alloc_fast_raw(new_page)
        };
        if !p.is_null() {
            // SAFETY: `p` was just popped from owned `new_page` of `block_size`.
            return unsafe { self.finish_alloc(new_page, p, bin, block_size, size) };
        }
        p
    }

    #[cold]
    #[inline(never)]
    unsafe fn unfull_page(&mut self, page: *mut Page) {
        // SAFETY: `page` is currently linked in `self.pages[BIN_FULL]`.
        unsafe {
            let bin = (*page).bin as usize;
            (*page).disarm();
            self.pages[BIN_FULL].remove(page);
            (*page).is_full = false;
            self.pages[bin].push_front(page);
            self.set_direct_page_for_bin(bin, page);
        }
    }

    #[cold]
    #[inline(never)]
    fn drain_delayed(&mut self) {
        if self.thread_delayed_free.is_null() {
            return;
        }
        // SAFETY: WORD_SIZE-aligned inbox is stable until close_inbox. Each detached
        // block remains counted as used, pinning its page_map_l1_index mapping.
        unsafe {
            let mut node = (*self.thread_delayed_free).swap(ptr::null_mut(), Ordering::Acquire);
            while !node.is_null() {
                let next = (*node).next;
                let page = self.subproc.lookup_live(node.addr() as u64);
                if (*page).is_full {
                    self.unfull_page(page)
                }
                Page::free_local_raw(page, node.cast());
                node = next;
            }
        }
    }
    fn close_inbox(&mut self) {
        let Some(p) = ptr::NonNull::new(self.thread_delayed_free) else {
            return;
        };
        let mut page = self.pages[BIN_FULL].first;
        // SAFETY: disarm joins outstanding publishers on each owned Full page.
        unsafe {
            while !page.is_null() {
                (*page).disarm();
                page = (*page).next;
            }
        }
        self.drain_delayed();
        let os = self.subproc.os();
        // SAFETY: no Full page can reach this WORD_SIZE-aligned OS allocation now.
        unsafe { os.free(p.cast(), os.page_size(), os.page_size()) }
        self.thread_delayed_free = ptr::null_mut();
    }
    #[cold]
    #[inline(never)]
    fn tick_empty(&mut self) {
        for bin in 1..BIN_FULL {
            let mut page = self.pages[bin].first;
            while !page.is_null() {
                // SAFETY: owner alone mutates Active queues. retire_tick expires only
                // empty pages after collecting all outstanding counted frees.
                unsafe {
                    let next = (*page).next;
                    Page::collect_free_raw(page);
                    if (*page).used == 0 {
                        if (*page).retire_expire == 0 {
                            (*page).retire_expire = 3
                        }
                        (*page).retire_expire = mi_core::retire_tick((*page).retire_expire);
                        if (*page).retire_expire == 0 {
                            self.pages[bin].remove(page);
                            self.clear_direct_page(page);
                            self.subproc.retire_page(page);
                        }
                    }
                    page = next;
                }
            }
        }
        self.subproc.purge(false);
    }
    fn clear_direct_page(&mut self, page: *mut Page) {
        let empty = empty_page_ptr();
        for slot in &mut self.pages_direct {
            if *slot == page {
                *slot = empty;
            }
        }
    }

    fn set_direct_page_for_bin(&mut self, bin: usize, page: *mut Page) {
        // Instrumented/hardened heaps route every request through the slow/sampling decision.
        let page = if self.subproc.sampling() || self.needs_slow_alloc() {
            empty_page_ptr()
        } else {
            page
        };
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
        mi_core::direct_page_index(size).is_some_and(|w| self.pages_direct[w] != empty_page_ptr())
    }
}

impl<M: OsMemory> Drop for Theap<'_, M> {
    fn drop(&mut self) {
        self.flush_stats();
        self.subproc.counters().threads.decrease(1);
        self.close_inbox();
        self.pages_direct.fill(empty_page_ptr());
        let mut bin = 1usize;
        while bin < BIN_COUNT {
            loop {
                let page = self.pages[bin].first;
                if page.is_null() {
                    break;
                }
                // SAFETY: `page` is owned by this `Theap` and unlinked before abandoning.
                unsafe {
                    self.pages[bin].remove(page);
                    self.subproc.abandon_page(page);
                }
            }
            bin += 1;
        }
        if self.in_threadpool {
            let _ = self.subproc.purge(false);
        }
    }
}
