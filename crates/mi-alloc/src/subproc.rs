//! Shared `Subproc` domain managing multi-chunk lazy arenas, huge/offset allocations,
//! delayed purging, QSBR, and abandoned pages (`src/heap/subproc.c`).

use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use mi_core::{ARENA_SLICE_SIZE, BIN_COUNT};
use mi_sys::{OsAllocInfo, OsMemory, OsProtect};

use crate::arena::Arena;
use crate::page::{Page, PageInit, PageSpan};
use crate::page_map::PageMap;
use crate::profile::HeapProfiler;
use crate::qsbr::{Node, QsbrDomain, Retired};
use crate::stats::{AtomicMiStats, MiStats};

const MAX_ARENAS: usize = 64;
const DEFAULT_PURGE_DELAY_MS: u64 = 10;

/// Area metadata reported by [`Subproc::visit_abandoned_blocks`] and `Theap::visit_blocks_ex`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HeapAreaInfo {
    pub blocks: *mut u8,
    pub reserved: usize,
    pub committed: usize,
    pub used: usize,
    pub block_size: usize,
    pub full_block_size: usize,
    pub heap_tag: i32,
}

struct PageMapStorage {
    owned: PageMap,
    shared: Option<&'static PageMap>,
}

impl PageMapStorage {
    #[inline(always)]
    fn as_ref(&self) -> &PageMap {
        self.shared.unwrap_or(&self.owned)
    }

    #[inline(always)]
    fn as_mut(&mut self) -> Option<&mut PageMap> {
        if self.shared.is_none() {
            Some(&mut self.owned)
        } else {
            None
        }
    }
}

/// Owns a dedicated mapping until its single PageMap entry is published.
struct PendingMapping<'a, M: OsMemory> {
    os: &'a M,
    info: OsAllocInfo,
    align: usize,
    protected: Option<NonNull<u8>>,
}

impl<M: OsMemory> PendingMapping<'_, M> {
    fn publish(self) {
        core::mem::forget(self);
    }
}

impl<M: OsMemory> Drop for PendingMapping<'_, M> {
    fn drop(&mut self) {
        if let Some(ptr) = self.protected {
            // SAFETY: sample_guarded_layout bounds this protected trailing page.
            let _ = unsafe {
                self.os
                    .protect(ptr, self.os.page_size(), OsProtect::ReadWrite)
            };
        }
        // SAFETY: align_up sized this unpublished mapping. Return the exact
        // allocation and alignment to its original backend once.
        unsafe { self.os.free(self.info.ptr, self.info.size, self.align) };
    }
}

/// Snapshot of [`Subproc`] accounting statistics.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SubprocStats {
    pub active_arenas: usize,
    pub active_pages: usize,
    pub abandoned_pages: usize,
    pub reclaimed_pages: usize,
    pub huge_alloc_bytes: usize,
    pub purged_bytes: usize,
    pub guarded_allocs: usize,
}

/// Shared allocator sub-process domain (`mi_subproc_t`).
pub struct Subproc<M: OsMemory> {
    os: M,
    page_map: PageMapStorage,

    detailed_stats: AtomicMiStats,
    profiler: HeapProfiler,
    arenas: [AtomicPtr<Node<Arena>>; MAX_ARENAS],
    retired: Retired<Arena>,
    abandoned: [AtomicUsize; BIN_COUNT],
    purge_delay_ms: AtomicU64,
    purge_extend_delay_ms: AtomicU64,
    purge_disabled: AtomicBool,
    high_water_mark_bytes: AtomicUsize,
    eager: AtomicBool,
    arena_eager_commit: AtomicI64,
    eager_commit_delay: AtomicUsize,
    arena_purge_mult: AtomicU64,
    max_segment_reclaim: AtomicUsize,
    abandoned_reclaim_on_free: AtomicBool,
    target_segments_per_thread: AtomicUsize,
    allow_large_os_pages: AtomicBool,
    allow_thp: AtomicBool,
    use_numa_nodes: AtomicUsize,
    visit_abandoned: AtomicBool,
    destroy_on_exit: AtomicBool,
    decommit: AtomicBool,
    abandoned_page_purge: AtomicBool,
    disallow_os_alloc: AtomicBool,
    disallow_arena_alloc: AtomicBool,
    secure_level: AtomicU8,
    guarded_sample_rate: AtomicU64,
    guarded_counter: AtomicU64,
    guarded_min: AtomicUsize,
    guarded_max: AtomicUsize,
    guarded_precise: AtomicBool,
    generic_collect_period: AtomicU64,
    arena_reserve_slices: AtomicUsize,
    huge_lock: AtomicBool,
    huge_head: AtomicPtr<Page>,
    guarded_allocs: AtomicUsize,
    active_arenas: AtomicUsize,
    active_pages: AtomicUsize,
    abandoned_pages: AtomicUsize,
    reclaimed_pages: AtomicUsize,
    huge_alloc_bytes: AtomicUsize,
    purged_bytes: AtomicUsize,
}

impl<M: OsMemory> Subproc<M> {
    /// Creates a new [`Subproc`] backed by `os`.
    #[must_use]
    pub fn new(os: M) -> Self {
        Self::with_storage(
            os,
            PageMapStorage {
                owned: PageMap::new(),
                shared: None,
            },
        )
    }

    /// Creates a new [`Subproc`] sharing a process-global [`PageMap`].
    #[must_use]
    pub fn new_with_shared_page_map(os: M, page_map: &'static PageMap) -> Self {
        Self::with_storage(
            os,
            PageMapStorage {
                owned: PageMap::new(),
                shared: Some(page_map),
            },
        )
    }

    fn with_storage(os: M, page_map: PageMapStorage) -> Self {
        Self {
            os,
            page_map,

            detailed_stats: AtomicMiStats::new(),
            profiler: HeapProfiler::new(),
            arenas: [const { AtomicPtr::new(ptr::null_mut()) }; MAX_ARENAS],
            retired: Retired::new(),
            abandoned: [const { AtomicUsize::new(0) }; BIN_COUNT],
            purge_delay_ms: AtomicU64::new(DEFAULT_PURGE_DELAY_MS),
            purge_extend_delay_ms: AtomicU64::new(0),
            purge_disabled: AtomicBool::new(false),
            high_water_mark_bytes: AtomicUsize::new(0),
            eager: AtomicBool::new(false),
            arena_eager_commit: AtomicI64::new(0),
            eager_commit_delay: AtomicUsize::new(1),
            arena_purge_mult: AtomicU64::new(1),
            max_segment_reclaim: AtomicUsize::new(10),
            abandoned_reclaim_on_free: AtomicBool::new(true),
            target_segments_per_thread: AtomicUsize::new(0),
            allow_large_os_pages: AtomicBool::new(false),
            allow_thp: AtomicBool::new(true),
            use_numa_nodes: AtomicUsize::new(0),
            visit_abandoned: AtomicBool::new(false),
            destroy_on_exit: AtomicBool::new(false),
            decommit: AtomicBool::new(true),
            abandoned_page_purge: AtomicBool::new(false),
            disallow_os_alloc: AtomicBool::new(false),
            disallow_arena_alloc: AtomicBool::new(false),
            secure_level: AtomicU8::new(0),
            guarded_sample_rate: AtomicU64::new(0),
            guarded_counter: AtomicU64::new(0),
            guarded_min: AtomicUsize::new(0),
            guarded_max: AtomicUsize::new(0),
            guarded_precise: AtomicBool::new(false),
            generic_collect_period: AtomicU64::new(0),
            arena_reserve_slices: AtomicUsize::new(0),
            huge_lock: AtomicBool::new(false),
            huge_head: AtomicPtr::new(ptr::null_mut()),
            guarded_allocs: AtomicUsize::new(0),
            active_arenas: AtomicUsize::new(0),
            active_pages: AtomicUsize::new(0),
            abandoned_pages: AtomicUsize::new(0),
            reclaimed_pages: AtomicUsize::new(0),
            huge_alloc_bytes: AtomicUsize::new(0),
            purged_bytes: AtomicUsize::new(0),
        }
    }

    /// Returns a shared reference to the underlying [`OsMemory`] backend.
    #[must_use]
    pub fn os(&self) -> &M {
        &self.os
    }

    /// Returns a shared reference to the [`QsbrDomain`] for epoch-based reclamation.
    #[must_use]
    pub fn qsbr(&self) -> &QsbrDomain {
        &self.page_map.as_ref().domain
    }

    /// Configures the delayed purge grace period in milliseconds (default: 10 ms).
    pub fn set_purge_delay_ms(&self, ms: u64) {
        self.purge_delay_ms.store(ms, Ordering::Relaxed);
    }

    /// Configures the committed-memory high-water mark in bytes (`0` disables threshold forcing).
    pub fn set_high_water_mark(&self, bytes: usize) {
        self.high_water_mark_bytes.store(bytes, Ordering::Relaxed);
    }

    /// Enables or disables `secure` mode (level 1 when enabled, 0 when disabled).
    pub fn set_secure(&self, enabled: bool) {
        self.secure_level.store(u8::from(enabled), Ordering::Release);
    }

    /// Returns whether `secure` mode is enabled (`secure_level > 0`).
    #[must_use]
    pub fn is_secure(&self) -> bool {
        self.secure_level() > 0
    }

    /// Sets the `MI_SECURE` hardening level, clamped to `mi_core::MAX_SECURE_LEVEL`.
    pub fn set_secure_level(&self, level: u8) {
        self.secure_level
            .store(level.min(mi_core::MAX_SECURE_LEVEL), Ordering::Release);
    }

    /// Returns the active `MI_SECURE` hardening level (`0..=mi_core::MAX_SECURE_LEVEL`).
    #[must_use]
    pub fn secure_level(&self) -> u8 {
        self.secure_level.load(Ordering::Acquire)
    }

    /// Configures the `sample-guarded` sampling rate (`0` disables guard-page sampling).
    pub fn set_guarded_sample_rate(&self, rate: u64) {
        self.guarded_sample_rate.store(rate, Ordering::Release);
    }

    pub fn set_eager_commit(&self, enabled: bool) {
        self.eager.store(enabled, Ordering::Relaxed);
    }
    pub fn set_purge_decommits(&self, enabled: bool) {
        self.decommit.store(enabled, Ordering::Relaxed);
    }
    pub fn set_guarded_sample_seed(&self, seed: u64) {
        self.guarded_counter.store(seed, Ordering::Relaxed);
    }

    pub fn set_guarded_min(&self, min: usize) {
        self.guarded_min.store(min, Ordering::Relaxed);
    }

    #[must_use]
    pub fn guarded_min(&self) -> usize {
        self.guarded_min.load(Ordering::Relaxed)
    }

    pub fn set_guarded_max(&self, max: usize) {
        self.guarded_max.store(max, Ordering::Relaxed);
    }

    #[must_use]
    pub fn guarded_max(&self) -> usize {
        self.guarded_max.load(Ordering::Relaxed)
    }

    pub fn set_guarded_precise(&self, enabled: bool) {
        self.guarded_precise.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn guarded_precise(&self) -> bool {
        self.guarded_precise.load(Ordering::Relaxed)
    }

    pub fn set_abandoned_page_purge(&self, enabled: bool) {
        self.abandoned_page_purge.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn abandoned_page_purge(&self) -> bool {
        self.abandoned_page_purge.load(Ordering::Relaxed)
    }

    pub fn set_disallow_os_alloc(&self, enabled: bool) {
        self.disallow_os_alloc.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn disallow_os_alloc(&self) -> bool {
        self.disallow_os_alloc.load(Ordering::Relaxed)
    }

    pub fn set_disallow_arena_alloc(&self, enabled: bool) {
        self.disallow_arena_alloc.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn disallow_arena_alloc(&self) -> bool {
        self.disallow_arena_alloc.load(Ordering::Relaxed)
    }

    pub fn set_purge_extend_delay_ms(&self, ms: u64) {
        self.purge_extend_delay_ms.store(ms, Ordering::Relaxed);
    }

    #[must_use]
    pub fn purge_extend_delay_ms(&self) -> u64 {
        self.purge_extend_delay_ms.load(Ordering::Relaxed)
    }

    pub fn set_generic_collect_period(&self, period: u64) {
        self.generic_collect_period.store(period, Ordering::Relaxed);
    }

    #[must_use]
    pub fn generic_collect_period(&self) -> u64 {
        self.generic_collect_period.load(Ordering::Relaxed)
    }

    pub fn set_arena_reserve_slices(&self, slices: usize) {
        self.arena_reserve_slices.store(slices, Ordering::Relaxed);
    }

    #[must_use]
    pub fn arena_reserve_slices(&self) -> usize {
        self.arena_reserve_slices.load(Ordering::Relaxed)
    }

    pub fn set_purge_disabled(&self, disabled: bool) {
        self.purge_disabled.store(disabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn purge_disabled(&self) -> bool {
        self.purge_disabled.load(Ordering::Relaxed)
    }

    pub fn set_arena_eager_commit(&self, mode: i64) {
        self.arena_eager_commit.store(mode, Ordering::Relaxed);
    }

    pub fn set_eager_commit_delay(&self, delay: usize) {
        self.eager_commit_delay.store(delay, Ordering::Relaxed);
    }

    pub fn set_arena_purge_mult(&self, mult: u64) {
        self.arena_purge_mult.store(mult, Ordering::Relaxed);
    }

    pub fn set_max_segment_reclaim(&self, max: usize) {
        self.max_segment_reclaim.store(max, Ordering::Relaxed);
    }

    pub fn set_abandoned_reclaim_on_free(&self, enabled: bool) {
        self.abandoned_reclaim_on_free
            .store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn abandoned_reclaim_on_free(&self) -> bool {
        self.abandoned_reclaim_on_free.load(Ordering::Relaxed)
    }

    pub fn set_target_segments_per_thread(&self, target: usize) {
        self.target_segments_per_thread
            .store(target, Ordering::Relaxed);
    }

    #[must_use]
    pub fn target_segments_per_thread(&self) -> usize {
        self.target_segments_per_thread.load(Ordering::Relaxed)
    }

    pub fn set_allow_large_os_pages(&self, enabled: bool) {
        self.allow_large_os_pages.store(enabled, Ordering::Relaxed);
    }

    pub fn set_allow_thp(&self, enabled: bool) {
        self.allow_thp.store(enabled, Ordering::Relaxed);
    }

    pub fn set_use_numa_nodes(&self, nodes: usize) {
        self.use_numa_nodes.store(nodes, Ordering::Relaxed);
    }

    #[must_use]
    pub fn use_numa_nodes(&self) -> usize {
        self.use_numa_nodes.load(Ordering::Relaxed)
    }

    pub fn set_visit_abandoned(&self, enabled: bool) {
        self.visit_abandoned.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn visit_abandoned_enabled(&self) -> bool {
        self.visit_abandoned.load(Ordering::Relaxed)
    }

    pub fn set_destroy_on_exit(&self, enabled: bool) {
        self.destroy_on_exit.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn destroy_on_exit(&self) -> bool {
        self.destroy_on_exit.load(Ordering::Relaxed)
    }

    /// Reserves `pages` 1 GiB huge OS pages at startup and registers them as arenas.
    #[cold]
    #[inline(never)]
    pub fn reserve_huge_os_pages_startup(&self, pages: usize, numa_node: i32) -> usize {
        const ONE_GIB: usize = 1usize << 30;
        let mut reserved = 0usize;
        for i in 0..pages {
            let node = if numa_node >= 0 {
                numa_node
            } else {
                let count = self.os.numa_node_count().max(1);
                (i % count) as i32
            };
            // SAFETY: `ONE_GIB > 0` requests one 1 GiB huge-page arena.
            let Ok(info) = (unsafe { self.os.reserve_huge_os_pages(ONE_GIB, node) }) else {
                break;
            };
            // SAFETY: Newly reserved OS mapping is owned by this `Subproc` for its lifetime.
            if unsafe {
                self.register_external_arena(info.ptr, info.size, true, info.is_zero, false)
            }
            .is_some()
            {
                reserved += 1;
            } else {
                // SAFETY: Registration failed; release the exact mapping back to OS.
                unsafe { self.os.free(info.ptr, info.size, ONE_GIB) };
                break;
            }
        }
        reserved
    }

    pub(crate) fn sampling(&self) -> bool {
        self.guarded_sample_rate.load(Ordering::Acquire) != 0 || self.profiler.sample_period() != 0
    }
    pub(crate) fn counters(&self) -> &AtomicMiStats {
        &self.detailed_stats
    }

    /// Advances the sampling counter and returns `true` when this allocation should be guarded.
    #[inline]
    pub fn should_sample_guarded(&self) -> bool {
        let rate = self.guarded_sample_rate.load(Ordering::Acquire);
        if rate == 0 {
            return false;
        }
        let count = self.guarded_counter.fetch_add(1, Ordering::Relaxed);
        mi_core::sample_guarded_should_trigger(mi_core::sample_mix(count), rate)
    }

    /// Returns `true` when `size` falls in `[guarded_min, guarded_max]` and guarded sampling triggers.
    #[inline]
    pub fn should_sample_guarded_for_size(&self, size: usize) -> bool {
        let min = self.guarded_min.load(Ordering::Relaxed);
        let max = self.guarded_max.load(Ordering::Relaxed);
        if !mi_core::guarded_size_in_range(size, min, max) {
            return false;
        }
        self.should_sample_guarded()
    }

    /// Includes normal blocks published by Theap::flush_stats, collect or drop.
    /// Returns a snapshot of detailed per-bin and subproc-wide statistics (`mi_stats_t`).
    #[must_use]
    pub fn detailed_stats(&self) -> MiStats {
        self.detailed_stats.snapshot()
    }

    /// Records a normal-bin allocation in [`MiStats`].
    #[inline]
    pub fn record_bin_alloc(&self, bin: usize, bytes: usize) {
        self.detailed_stats.record_bin_alloc(bin, bytes);
    }

    /// Records a normal-bin free in [`MiStats`].
    #[inline]
    pub fn record_bin_free(&self, bin: usize, bytes: usize) {
        self.detailed_stats.record_bin_free(bin, bytes);
    }

    /// Returns a shared reference to the sampling [`HeapProfiler`].
    #[must_use]
    pub fn profiler(&self) -> &HeapProfiler {
        &self.profiler
    }

    /// Configures the heap profiler byte sampling period (`0` disables sampling).
    pub fn set_profile_sample_period(&self, period_bytes: u64) {
        self.profiler.set_sample_period(period_bytes);
    }

    /// Returns a snapshot of subproc accounting counters.
    #[must_use]
    pub fn stats(&self) -> SubprocStats {
        SubprocStats {
            active_arenas: self.active_arenas.load(Ordering::Relaxed),
            active_pages: self.active_pages.load(Ordering::Relaxed),
            abandoned_pages: self.abandoned_pages.load(Ordering::Relaxed),
            reclaimed_pages: self.reclaimed_pages.load(Ordering::Relaxed),
            huge_alloc_bytes: self.huge_alloc_bytes.load(Ordering::Relaxed),
            purged_bytes: self.purged_bytes.load(Ordering::Relaxed),
            guarded_allocs: self.guarded_allocs.load(Ordering::Relaxed),
        }
    }

    /// Wait-free O(1) lookup resolving an address to its owning `*mut Page`.
    #[inline(always)]
    pub fn lookup_page(&self, addr: u64) -> *mut Page {
        self.page_map.as_ref().lookup(addr)
    }

    #[inline(always)]
    pub(crate) unsafe fn lookup_live(&self, addr: u64) -> *mut Page {
        // SAFETY: live block pins its mapping at page_map_l1_index until deallocation.
        unsafe { self.page_map.as_ref().lookup_live(addr) }
    }

    /// Allocates and registers a fresh [`Page`] for `bin` owned by `owner_tid`.
    #[cold]
    #[inline(never)]
    pub fn alloc_fresh_page(
        &self,
        bin: usize,
        block_size: usize,
        owner_tid: usize,
    ) -> Option<*mut Page> {
        self.alloc_fresh_page_ex(bin, block_size, owner_tid, 0, 0, 0)
    }

    /// Allocates and registers a fresh [`Page`] with explicit `owner_heap_id`, `heap_tag`, and `arena_id`.
    #[cold]
    #[inline(never)]
    pub fn alloc_fresh_page_ex(
        &self,
        bin: usize,
        block_size: usize,
        owner_tid: usize,
        owner_heap_id: usize,
        heap_tag: i32,
        arena_id: usize,
    ) -> Option<*mut Page> {
        if arena_id == 0 && self.disallow_os_alloc.load(Ordering::Relaxed) {
            return None;
        }
        let slice_count = slices_for_block_size(block_size)?;
        let page_bytes = mi_core::checked_mul_bytes(slice_count, ARENA_SLICE_SIZE)?;
        let now_ms = self.os.clock_now_ms();

        let span = {
            let guard = self.qsbr().read_for(owner_tid);
            self.purge_arenas(now_ms, false, &guard);
            self.reserve_span(slice_count, arena_id, &guard)
        };
        self.drain_retired();
        let (arena_idx, slice_start, page_ptr, is_zero) = span?;
        let sec_level = self.secure_level.load(Ordering::Acquire);
        let mut keys = [0u64; 2];
        if sec_level >= 1 || cfg!(feature = "debug-full") {
            let mut raw = [0u8; 16];
            if self.os.fill_random(&mut raw).is_ok() {
                keys[0] = u64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]);
                keys[1] = u64::from_le_bytes([
                    raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
                ]);
            }
            if keys[0] == 0 && keys[1] == 0 {
                self.return_span(arena_idx, slice_start, slice_count, now_ms, 0);
                return None;
            }
        }
        let os_page_size = self.os.page_size();
        let mut usable_bytes = page_bytes;
        let mut guard_ptr = ptr::null_mut();
        let mut guard_size = 0usize;
        if sec_level >= 2 {
            if let Some((u_bytes, guard_offset)) =
                mi_core::secure_page_guard_layout(page_bytes, os_page_size)
            {
                // SAFETY: `guard_offset + os_page_size <= page_bytes` per `secure_page_guard_layout`,
                // and `page_ptr` is an exclusively owned committed span of `page_bytes`.
                let gp = unsafe { NonNull::new_unchecked(page_ptr.as_ptr().add(guard_offset)) };
                // SAFETY: `gp` is OS-page-aligned and within the committed span.
                if unsafe { self.os.protect(gp, os_page_size, OsProtect::NoAccess) }.is_err() {
                    self.return_span(arena_idx, slice_start, slice_count, now_ms, 0);
                    return None;
                }
                usable_bytes = u_bytes;
                guard_ptr = gp.as_ptr();
                guard_size = os_page_size;
            }
        }
        let rollback = || {
            if guard_size > 0 {
                if let Some(gp) = NonNull::new(guard_ptr) {
                    // SAFETY: `gp` was protected as `NoAccess` above; restore `ReadWrite` before returning span.
                    let _ = unsafe { self.os.protect(gp, guard_size, OsProtect::ReadWrite) };
                }
            }
            self.return_span(arena_idx, slice_start, slice_count, now_ms, 0);
        };
        let has_padding = (sec_level >= 3 || cfg!(feature = "debug-full"))
            && block_size > mi_core::PADDING_CANARY_SIZE;
        // SAFETY: `page_ptr` is a freshly allocated, 64 KiB-aligned span of `usable_bytes` committed bytes.
        let Some(page) = (unsafe {
            Page::init_in_place(
                page_ptr,
                usable_bytes,
                block_size,
                PageInit {
                    bin: bin as u8,
                    span: PageSpan {
                        arena_idx: arena_idx as u16,
                        slice_start: slice_start as u32,
                        slice_count: slice_count as u32,
                    },
                    owner_tid,
                    is_zero_init: is_zero,
                    is_secure: sec_level >= 1,
                    secure_level: sec_level,
                    has_padding,
                    keys,
                },
            )
        }) else {
            rollback();
            return None;
        };
        // SAFETY: `page` was just initialized in place and is exclusively owned.
        unsafe {
            (*page.as_ptr()).heap_tag = heap_tag;
            (*page.as_ptr()).subproc_ptr = (self as *const Self).cast();
            (*page.as_ptr())
                .owner_heap_id
                .store(owner_heap_id, Ordering::Release);
            if guard_size > 0 {
                (*page.as_ptr()).guard_ptr = guard_ptr;
                (*page.as_ptr()).guard_size = guard_size;
            }
        }
        // SAFETY: exclusive slice ownership and `page_map_l1_index` bound this registration,
        // `page_ptr` spans `slice_count` slices, and `usable_bytes` is the usable page span.
        let mapped = unsafe {
            let ok = self.page_map.as_ref().set_range(
                &self.os,
                page_ptr.as_ptr().addr() as u64,
                slice_count,
                page.as_ptr(),
            );
            if ok {
                crate::sanitizer::track_init_page(page_ptr.as_ptr(), usable_bytes);
            }
            ok
        };
        if !mapped {
            rollback();
            return None;
        }
        self.active_pages.fetch_add(1, Ordering::Relaxed);
        self.detailed_stats.pages.increase(1);
        Some(page.as_ptr())
    }

    #[inline]
    fn lock_huge(&self) {
        while self
            .huge_lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn unlock_huge(&self) {
        self.huge_lock.store(false, Ordering::Release);
    }

    unsafe fn link_huge_page(&self, page: *mut Page, owner_heap_id: usize, heap_tag: i32) {
        self.lock_huge();
        // SAFETY: `huge_lock` serializes all mutations to `huge_head` and huge `Page` links.
        unsafe {
            (*page).owner_heap_id.store(owner_heap_id, Ordering::Release);
            (*page).heap_tag = heap_tag;
            let head = self.huge_head.load(Ordering::Relaxed);
            (*page).prev = ptr::null_mut();
            (*page).next = head;
            if !head.is_null() {
                (*head).prev = page;
            }
            self.huge_head.store(page, Ordering::Relaxed);
        }
        self.unlock_huge();
    }

    unsafe fn unlink_huge_page(&self, page: *mut Page) {
        self.lock_huge();
        // SAFETY: `huge_lock` serializes all mutations to `huge_head` and huge `Page` links.
        unsafe {
            let prev = (*page).prev;
            let next = (*page).next;
            if !prev.is_null() {
                (*prev).next = next;
            } else if self.huge_head.load(Ordering::Relaxed) == page {
                self.huge_head.store(next, Ordering::Relaxed);
            }
            if !next.is_null() {
                (*next).prev = prev;
            }
            (*page).prev = ptr::null_mut();
            (*page).next = ptr::null_mut();
        }
        self.unlock_huge();
    }

    /// Visits all live huge pages owned by `owner_heap_id`.
    pub fn visit_huge_pages<F>(&self, owner_heap_id: usize, visit_blocks: bool, mut visitor: F) -> bool
    where
        F: FnMut(HeapAreaInfo, *mut u8) -> bool,
    {
        self.lock_huge();
        // SAFETY: `huge_lock` pins `huge_head` and all linked huge `Page`s during traversal.
        let ok = unsafe {
            let mut cur = self.huge_head.load(Ordering::Relaxed);
            let mut cont = true;
            while !cur.is_null() {
                let next = (*cur).next;
                if (*cur).owner_heap_id.load(Ordering::Acquire) == owner_heap_id {
                    let bsize = Page::usable_block_size_raw(cur);
                    let area = HeapAreaInfo {
                        blocks: (*cur).start,
                        reserved: (*cur).huge_alloc_bytes,
                        committed: (*cur).huge_alloc_bytes,
                        used: 1,
                        block_size: bsize,
                        full_block_size: (*cur).block_size,
                        heap_tag: (*cur).heap_tag,
                    };
                    if !visitor(area, ptr::null_mut())
                        || (visit_blocks && !visitor(area, (*cur).start))
                    {
                        cont = false;
                        break;
                    }
                }
                cur = next;
            }
            cont
        };
        self.unlock_huge();
        ok
    }

    /// Frees all huge pages owned by `owner_heap_id` (`mi_heap_destroy`).
    ///
    /// # Safety
    /// Caller must ensure no live pointers from those huge pages will be accessed afterward.
    pub unsafe fn destroy_huge_pages(&self, owner_heap_id: usize) {
        loop {
            self.lock_huge();
            // SAFETY: `huge_lock` serializes access to `huge_head`.
            let found = unsafe {
                let mut cur = self.huge_head.load(Ordering::Relaxed);
                let mut target = ptr::null_mut();
                while !cur.is_null() {
                    if (*cur).owner_heap_id.load(Ordering::Acquire) == owner_heap_id {
                        target = cur;
                        break;
                    }
                    cur = (*cur).next;
                }
                target
            };
            self.unlock_huge();
            if found.is_null() {
                break;
            }
            // SAFETY: `found` is a live huge page owned by `owner_heap_id`.
            unsafe { self.free_huge_page(found) };
        }
    }

    /// Detaches all huge pages owned by `owner_heap_id` (`mi_heap_delete`).
    pub fn detach_huge_pages(&self, owner_heap_id: usize) {
        self.lock_huge();
        // SAFETY: `huge_lock` serializes access to `huge_head`.
        unsafe {
            let mut cur = self.huge_head.load(Ordering::Relaxed);
            while !cur.is_null() {
                if (*cur).owner_heap_id.load(Ordering::Acquire) == owner_heap_id {
                    (*cur).owner_heap_id.store(0, Ordering::Release);
                    (*cur).owner_heap_ptr.store(ptr::null_mut(), Ordering::Release);
                }
                cur = (*cur).next;
            }
        }
        self.unlock_huge();
    }

    /// Allocates a dedicated huge OS-backed page aligned so `(ptr.addr() + offset) % align == 0`.
    #[cold]
    #[inline(never)]
    pub fn alloc_huge_page_at(
        &self,
        size: usize,
        align: usize,
        offset: usize,
        owner_tid: usize,
    ) -> Option<*mut u8> {
        self.alloc_huge_page_at_ex(size, align, offset, owner_tid, 0, 0)
    }

    /// Allocates a dedicated huge OS-backed page with explicit `owner_heap_id` and `heap_tag`.
    #[cold]
    #[inline(never)]
    pub fn alloc_huge_page_at_ex(
        &self,
        size: usize,
        align: usize,
        offset: usize,
        owner_tid: usize,
        owner_heap_id: usize,
        heap_tag: i32,
    ) -> Option<*mut u8> {
        if self.disallow_os_alloc.load(Ordering::Relaxed) {
            return None;
        }
        if align == 0 || !align.is_power_of_two() {
            return None;
        }
        let eff_align = align.max(64);
        let min_end = size_of::<Page>().checked_add(offset)?;
        let aligned_end = mi_core::align_up(min_end, eff_align)?;
        let data_offset = aligned_end - offset;
        let total_raw = data_offset.checked_add(size.max(1))?;
        let alloc_align = eff_align.max(ARENA_SLICE_SIZE);
        let alloc_bytes = mi_core::align_up(total_raw, self.os.page_size())?;

        // SAFETY: `alloc_bytes > 0` and `alloc_align` is a power of two `>= page_size`.
        let info = unsafe { self.os.alloc_aligned(alloc_bytes, alloc_align) }.ok()?;
        let pending = PendingMapping {
            os: &self.os,
            info,
            align: alloc_align,
            protected: None,
        };
        // SAFETY: `info.ptr` is committed, `alloc_align`-aligned, and `info.size >= alloc_bytes`.
        let page = unsafe {
            Page::init_huge_in_place(info.ptr, info.size, alloc_align, data_offset, owner_tid)
        }?;

        // SAFETY: `data_offset < info.size` within the newly allocated huge page.
        let data_ptr = unsafe {
            (*page.as_ptr()).subproc_ptr = (self as *const Self).cast();
            (*page.as_ptr()).start
        };
        let map_addr = mi_core::arena_slice_align_down(data_ptr.addr()) as u64;

        // SAFETY: exclusive slice ownership and page_map_l1_index bound this registration.
        let mapped = unsafe {
            self.page_map
                .as_ref()
                .set_range(&self.os, map_addr, 1, page.as_ptr())
        };
        if !mapped {
            return None;
        }
        pending.publish();
        // SAFETY: `page` is live and exclusively owned before publication.
        unsafe { self.link_huge_page(page.as_ptr(), owner_heap_id, heap_tag) };

        self.huge_alloc_bytes
            .fetch_add(info.size, Ordering::Relaxed);
        self.active_pages.fetch_add(1, Ordering::Relaxed);
        self.profiler
            .record_alloc(mi_core::BIN_HUGE, info.size, size, owner_tid as u64);
        self.detailed_stats.record_huge_alloc(info.size);
        self.detailed_stats.pages.increase(1);
        Some(data_ptr)
    }

    /// Allocates a dedicated huge OS-backed page (`offset = 0`).
    #[cold]
    #[inline(never)]
    pub fn alloc_huge_page(&self, size: usize, align: usize, owner_tid: usize) -> Option<*mut u8> {
        self.alloc_huge_page_at(size, align, 0, owner_tid)
    }

    /// Allocates a guarded OS-backed page with a trailing `NoAccess` guard page (`sample-guarded`).
    #[cold]
    #[inline(never)]
    pub fn alloc_guarded_page(&self, size: usize, owner_tid: usize) -> Option<*mut u8> {
        let os_page_size = self.os.page_size();
        let (total_bytes, mut data_offset, guard_offset) =
            mi_core::sample_guarded_layout(size_of::<Page>(), size, os_page_size)?;
        if self.guarded_precise.load(Ordering::Relaxed) {
            data_offset = guard_offset
                .saturating_sub(size.max(1))
                .max(size_of::<Page>());
        }
        let alloc_align = os_page_size.max(ARENA_SLICE_SIZE);
        let alloc_bytes = mi_core::align_up(total_bytes, os_page_size)?;

        // SAFETY: `alloc_bytes > 0` and `alloc_align` is a power of two `>= page_size`.
        let info = unsafe { self.os.alloc_aligned(alloc_bytes, alloc_align) }.ok()?;
        let mut pending = PendingMapping {
            os: &self.os,
            info,
            align: alloc_align,
            protected: None,
        };
        // SAFETY: `info.ptr` is committed, `alloc_align`-aligned, and `info.size >= alloc_bytes`.
        let page = unsafe {
            Page::init_guarded_in_place(
                info.ptr,
                info.size,
                data_offset,
                guard_offset,
                os_page_size,
                owner_tid,
            )
        }?;

        // SAFETY: `guard_ptr` points to the trailing `os_page_size` guard page inside `info.ptr`.
        let guard_nn = NonNull::new(unsafe { (*page.as_ptr()).guard_ptr });
        if let Some(gp) = guard_nn {
            // SAFETY: `gp` is a committed OS-page-aligned region of `os_page_size` bytes.
            unsafe { self.os.protect(gp, os_page_size, OsProtect::NoAccess) }.ok()?;
            pending.protected = Some(gp);
        }

        // SAFETY: `data_offset < guard_offset < info.size` within the newly allocated guarded page.
        let data_ptr = unsafe {
            (*page.as_ptr()).subproc_ptr = (self as *const Self).cast();
            (*page.as_ptr()).start
        };
        let map_addr = mi_core::arena_slice_align_down(data_ptr.addr()) as u64;

        let mapped = {
            // SAFETY: exclusive slice ownership and page_map_l1_index bound this registration.
            unsafe {
                self.page_map
                    .as_ref()
                    .set_range(&self.os, map_addr, 1, page.as_ptr())
            }
        };
        if !mapped {
            return None;
        }
        pending.publish();
        // SAFETY: `page` is live and exclusively owned before publication.
        unsafe { self.link_huge_page(page.as_ptr(), 0, 0) };

        self.huge_alloc_bytes
            .fetch_add(info.size, Ordering::Relaxed);
        self.active_pages.fetch_add(1, Ordering::Relaxed);
        self.guarded_allocs.fetch_add(1, Ordering::Relaxed);
        self.profiler
            .record_alloc(mi_core::BIN_HUGE, info.size, size, owner_tid as u64);
        self.detailed_stats.record_huge_alloc(info.size);
        self.detailed_stats.pages.increase(1);
        self.detailed_stats
            .guarded_allocs
            .fetch_add(1, Ordering::Relaxed);
        Some(data_ptr)
    }

    /// Immediately unmaps and releases a dedicated huge page back to the OS.
    ///
    /// # Safety
    /// `page` must be a live huge `Page` (`is_huge == true`) allocated from this [`Subproc`]
    /// and not yet freed.
    #[cold]
    #[inline(never)]
    pub unsafe fn free_huge_page(&self, page: *mut Page) {
        if page.is_null() {
            return;
        }
        // SAFETY: `page` is a valid initialized huge `Page`.
        unsafe { self.unlink_huge_page(page) };
        // SAFETY: `page` is a valid initialized huge `Page`.
        let (data_addr, alloc_bytes, alloc_align, is_guarded, guard_ptr, guard_size) = unsafe {
            (
                (*page).start.addr(),
                (*page).huge_alloc_bytes,
                (*page).huge_alloc_align,
                (*page).is_guarded,
                (*page).guard_ptr,
                (*page).guard_size,
            )
        };
        if is_guarded {
            if let Some(gp) = NonNull::new(guard_ptr) {
                // SAFETY: Restore `ReadWrite` on the trailing guard page before unmapping.
                unsafe {
                    let _ = self.os.protect(gp, guard_size, OsProtect::ReadWrite);
                }
            }
        }
        let map_addr = mi_core::arena_slice_align_down(data_addr) as u64;
        {
            // SAFETY: exclusive slice ownership and page_map_l1_index bound this registration unmapping.
            unsafe {
                let _ = self
                    .page_map
                    .as_ref()
                    .set_range(&self.os, map_addr, 1, ptr::null_mut());
            }
        }
        self.huge_alloc_bytes
            .fetch_sub(alloc_bytes, Ordering::Relaxed);
        self.active_pages.fetch_sub(1, Ordering::Relaxed);
        self.detailed_stats.record_huge_free(alloc_bytes);
        self.detailed_stats.pages.decrease(1);
        if let Some(base) = NonNull::new(page.cast::<u8>()) {
            // SAFETY: `base`, `alloc_bytes`, and `alloc_align` match `alloc_aligned` in `alloc_huge_page_at`.
            unsafe {
                self.os.free(base, alloc_bytes, alloc_align);
            }
        }
    }

    /// Retires an arena-backed page, returning its slices to the arena for delayed purge.
    ///
    /// # Safety
    /// `page` must be an unlinked arena-backed `Page` belonging to this [`Subproc`].
    #[cold]
    #[inline(never)]
    pub unsafe fn retire_page(&self, page: *mut Page) {
        if page.is_null() {
            return;
        }
        // SAFETY: `page` is a valid initialized huge `Page`.
        unsafe { self.unlink_huge_page(page) };
        // SAFETY: `page` is a valid initialized `Page`.
        let is_huge = unsafe { (*page).is_huge };
        if is_huge {
            // SAFETY: Huge page is owned by `self` and detached from the heap.
            unsafe { self.free_huge_page(page) };
            return;
        }
        let now_ms = self.os.clock_now_ms();
        let base_delay = self
            .purge_delay_ms
            .load(Ordering::Relaxed)
            .saturating_add(self.purge_extend_delay_ms.load(Ordering::Relaxed));
        let delay_ms = if base_delay > 0 {
            base_delay.saturating_mul(self.arena_purge_mult.load(Ordering::Relaxed).max(1))
        } else {
            0
        };
        let hwm = self.high_water_mark_bytes.load(Ordering::Relaxed);

        // SAFETY: `page` is a valid initialized arena-backed `Page`.
        let (page_addr, arena_idx, slice_start, slice_count, guard_ptr, guard_size) = unsafe {
            (
                page.addr() as u64,
                (*page).arena_idx as usize,
                (*page).slice_start as usize,
                (*page).slice_count as usize,
                (*page).guard_ptr,
                (*page).guard_size,
            )
        };
        if guard_size > 0 {
            if let Some(gp) = NonNull::new(guard_ptr) {
                // SAFETY: `gp` was protected as `NoAccess` in `alloc_fresh_page`; restore
                // `ReadWrite` before returning the slices to the arena.
                unsafe {
                    let _ = self.os.protect(gp, guard_size, OsProtect::ReadWrite);
                }
            }
        }

        // SAFETY: exclusive slice ownership and page_map_l1_index bound this registration unmapping.
        unsafe {
            let _ = self
                .page_map
                .as_ref()
                .set_range(&self.os, page_addr, slice_count, ptr::null_mut());
        }
        self.return_span(arena_idx, slice_start, slice_count, now_ms, delay_ms);
        self.active_pages.fetch_sub(1, Ordering::Relaxed);
        self.detailed_stats.pages.decrease(1);

        if hwm > 0 {
            let mut committed = 0usize;
            {
                let _reader = self.qsbr().read();
                for slot in &self.arenas {
                    // SAFETY: qsbr_can_reclaim keeps published descriptors live.
                    if let Some(n) = unsafe { slot.load(Ordering::SeqCst).as_ref() } {
                        committed = committed.saturating_add(n.value.committed_bytes())
                    }
                }
            }
            if mi_core::high_water_purge_target(committed, hwm, 1) > 0 {
                self.purge(true);
            }
        }
    }
    fn return_span(&self, index: usize, start: usize, count: usize, now: u64, delay: u64) {
        // SAFETY: the live bitmap_range_valid span owns a reference until release.
        let node = unsafe { &*self.arenas[index].load(Ordering::Acquire) };
        node.value.free_slices_range(start, count, now, delay);
        node.release();
    }
    /// Registers an externally donated, slice-aligned memory region as a real [`Arena`].
    ///
    /// # Safety
    /// `base` must be `ARENA_SLICE_SIZE`-aligned and remain exclusively valid for `size` bytes
    /// for the lifetime of this [`Subproc`].
    #[cold]
    #[inline(never)]
    pub unsafe fn register_external_arena(
        &self,
        base: NonNull<u8>,
        size: usize,
        is_committed: bool,
        is_zero: bool,
        exclusive: bool,
    ) -> Option<usize> {
        let addr = base.as_ptr().addr();
        let end = addr.checked_add(size)?;
        let _guard = self.qsbr().read();
        for slot in &self.arenas {
            // SAFETY: QSBR read guard keeps published descriptors live.
            if let Some(n) = unsafe { slot.load(Ordering::SeqCst).as_ref() } {
                let a_start = n.value.base().as_ptr().addr();
                let a_end = a_start.saturating_add(n.value.size_bytes());
                if addr < a_end && a_start < end {
                    return None;
                }
            }
        }
        for (i, slot) in self.arenas.iter().enumerate() {
            if !slot.load(Ordering::SeqCst).is_null() {
                continue;
            }
            let id = i + 1;
            let fresh = Node::<Arena>::allocate(&self.os)?;
            // SAFETY: Caller guarantees `base` is slice-aligned and exclusively valid for `size` bytes.
            let Some(arena) = (unsafe {
                Arena::from_external(&self.os, base, size, is_committed, is_zero, exclusive, id)
            }) else {
                // SAFETY: `fresh` was just allocated and never published.
                unsafe { Node::free(fresh, &self.os) };
                return None;
            };
            let arena_bytes = arena.size_bytes();
            let committed = arena.committed_bytes();
            let p = fresh.as_ptr();
            // SAFETY: `fresh` is exclusively owned before publication.
            unsafe { ptr::addr_of_mut!((*p).value).write(arena) };
            if slot
                .compare_exchange(ptr::null_mut(), p, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                self.free_descriptor(fresh);
                continue;
            }
            self.active_arenas.fetch_add(1, Ordering::Relaxed);
            self.detailed_stats.arenas.increase(1);
            self.detailed_stats.reserved.increase(arena_bytes as i64);
            if committed > 0 {
                self.detailed_stats.committed.increase(committed as i64);
            }
            return Some(id);
        }
        None
    }

    /// Reserves OS memory (optionally using large/huge OS pages) and registers it as an [`Arena`].
    #[cold]
    #[inline(never)]
    pub fn reserve_os_arena(
        &self,
        size: usize,
        commit: bool,
        allow_large: bool,
        exclusive: bool,
    ) -> Option<usize> {
        if size == 0 {
            return None;
        }
        let aligned = mi_core::align_up(size, ARENA_SLICE_SIZE)?;
        let info = if commit && allow_large {
            // SAFETY: `aligned > 0`; falls back to ordinary slice-aligned reservation if large pages fail.
            unsafe { self.os.reserve_huge_os_pages(aligned, -1) }
                .or_else(|_| unsafe { self.os.reserve_aligned(aligned, ARENA_SLICE_SIZE, commit) })
                .ok()?
        } else {
            // SAFETY: `aligned > 0` and `ARENA_SLICE_SIZE` is a power of two >= OS page size.
            unsafe { self.os.reserve_aligned(aligned, ARENA_SLICE_SIZE, commit) }.ok()?
        };
        // SAFETY: Newly reserved OS mapping is owned by this `Subproc` for its lifetime.
        let id = unsafe {
            self.register_external_arena(info.ptr, info.size, commit, info.is_zero, exclusive)
        };
        if id.is_none() {
            // SAFETY: Registration failed; release the exact mapping back to OS.
            unsafe { self.os.free(info.ptr, info.size, ARENA_SLICE_SIZE) };
        }
        id
    }

    /// Returns `(base, size_bytes)` for an arena registered under `id`.
    #[must_use]
    pub fn arena_area(&self, id: usize) -> Option<(*mut u8, usize)> {
        if id == 0 {
            return None;
        }
        let _guard = self.qsbr().read();
        for slot in &self.arenas {
            // SAFETY: QSBR read guard keeps published descriptors live.
            if let Some(n) = unsafe { slot.load(Ordering::SeqCst).as_ref() } {
                if n.value.id() == id {
                    return Some((n.value.base().as_ptr(), n.value.size_bytes()));
                }
            }
        }
        None
    }

    /// Returns a snapshot `(id, base_addr, size_bytes, exclusive)` of all live arenas.
    pub fn arena_snapshot(&self) -> [Option<(usize, usize, usize, bool)>; MAX_ARENAS] {
        let mut out = [None; MAX_ARENAS];
        let _guard = self.qsbr().read();
        for (i, slot) in self.arenas.iter().enumerate() {
            // SAFETY: QSBR read guard keeps published descriptors live.
            if let Some(n) = unsafe { slot.load(Ordering::SeqCst).as_ref() } {
                out[i] = Some((
                    n.value.id(),
                    n.value.base().as_ptr().addr(),
                    n.value.size_bytes(),
                    n.value.is_exclusive(),
                ));
            }
        }
        out
    }

    #[cold]
    #[inline(never)]
    fn reserve_span(
        &self,
        count: usize,
        arena_id: usize,
        _guard: &crate::qsbr::Read<'_>,
    ) -> Option<(usize, usize, NonNull<u8>, bool)> {
        if arena_id != 0 {
            for (i, slot) in self.arenas.iter().enumerate() {
                let p = slot.load(Ordering::SeqCst);
                // SAFETY: QSBR read guard keeps `p` live.
                let Some(n) = (unsafe { p.as_ref() }) else {
                    continue;
                };
                if n.value.id() != arena_id || !n.acquire() {
                    continue;
                }
                if let Some((start, base, zero)) =
                    n.value
                        .claim(&self.os, count, Some(&self.detailed_stats.committed))
                {
                    return Some((i, start, base, zero));
                }
                n.release();
                return None;
            }
            return None;
        }

        // First try shared (non-exclusive) registered external/reserved arenas.
        for (i, slot) in self.arenas.iter().enumerate() {
            let p = slot.load(Ordering::SeqCst);
            // SAFETY: QSBR read guard keeps `p` live.
            let Some(n) = (unsafe { p.as_ref() }) else {
                continue;
            };
            if n.value.id() == 0 || n.value.is_exclusive() || !n.acquire() {
                continue;
            }
            if let Some((start, base, zero)) =
                n.value
                    .claim(&self.os, count, Some(&self.detailed_stats.committed))
            {
                return Some((i, start, base, zero));
            }
            n.release();
        }

        for (i, slot) in self.arenas.iter().enumerate() {
            loop {
                let mut p = slot.load(Ordering::SeqCst);
                let creating = p.is_null();
                if creating {
                    if self.disallow_arena_alloc.load(Ordering::Relaxed) {
                        return None;
                    }
                    let configured_slices = self.arena_reserve_slices.load(Ordering::Relaxed);
                    let slices = if i == 0 && configured_slices > 0 {
                        configured_slices.clamp(1, mi_core::ARENA_MAX_SLICES)
                    } else {
                        mi_core::arena_growth_slices(i)
                    };
                    let fresh = Node::<Arena>::allocate(&self.os)?;
                    let eager = self.eager.load(Ordering::Relaxed)
                        || self.allow_large_os_pages.load(Ordering::Relaxed)
                        || (self.arena_eager_commit.load(Ordering::Relaxed) == 1
                            && i >= self.eager_commit_delay.load(Ordering::Relaxed));
                    // SAFETY: arena_growth_slices bounds the reservation; this Subproc owns the OS.
                    let Some(arena) = (unsafe { Arena::new(&self.os, slices, eager) }) else {
                        // SAFETY: unpublished Node with its original align_up layout.
                        unsafe { Node::free(fresh, &self.os) };
                        return None;
                    };
                    p = fresh.as_ptr();
                    // SAFETY: Node::allocate covers the value with align_up and zeroed atomic metadata.
                    unsafe { ptr::addr_of_mut!((*p).value).write(arena) }
                    if slot
                        .compare_exchange(ptr::null_mut(), p, Ordering::SeqCst, Ordering::SeqCst)
                        .is_err()
                    {
                        self.free_descriptor(fresh);
                        continue;
                    }
                    if eager {
                        self.detailed_stats
                            .committed
                            .increase((slices * ARENA_SLICE_SIZE) as i64);
                    }
                    self.active_arenas.fetch_add(1, Ordering::Relaxed);
                    self.detailed_stats.arenas.increase(1);
                    self.detailed_stats
                        .reserved
                        .increase((slices * ARENA_SLICE_SIZE) as i64);
                }
                // SAFETY: qsbr_can_reclaim protects p through acquisition.
                let n = unsafe { &*p };
                if !creating && (n.value.is_exclusive() || !n.acquire()) {
                    if !n.value.is_exclusive() {
                        self.retired.unlink(slot, p);
                    }
                    if n.value.is_exclusive() {
                        break;
                    }
                    continue;
                }
                if let Some((start, base, zero)) =
                    n.value
                        .claim(&self.os, count, Some(&self.detailed_stats.committed))
                {
                    return Some((i, start, base, zero));
                }
                n.release();
                break;
            }
        }
        None
    }
    fn free_descriptor(&self, p: NonNull<Node<Arena>>) {
        // SAFETY: exclusive after failed publication or qsbr_can_reclaim.
        unsafe {
            ptr::addr_of!((*p.as_ptr()).value).read().release(&self.os);
            Node::free(p, &self.os)
        }
    }
    #[cold]
    #[inline(never)]
    pub fn purge(&self, force: bool) -> usize {
        if !force && self.purge_disabled.load(Ordering::Relaxed) {
            return 0;
        }
        let now = self.os.clock_now_ms();
        let purged = {
            let guard = self.qsbr().read();
            self.purge_arenas(now, force, &guard)
        };
        if force {
            self.page_map.as_ref().trim(&self.os);
        }
        self.drain_retired();
        purged
    }
    fn drain_retired(&self) {
        self.page_map.as_ref().drain(&self.os);
        self.retired.drain(self.qsbr(), |p| self.free_descriptor(p));
    }
    #[cold]
    #[inline(never)]
    fn purge_arenas(&self, now: u64, force: bool, _guard: &crate::qsbr::Read<'_>) -> usize {
        let mut purged = 0;
        for slot in &self.arenas {
            let p = slot.load(Ordering::SeqCst);
            // SAFETY: qsbr_can_reclaim protects the descriptor including during decommit.
            let Some(n) = (unsafe { p.as_ref() }) else {
                continue;
            };
            if !n.acquire() {
                continue;
            }
            let decommit = self.decommit.load(Ordering::Relaxed);
            let bytes = n.value.purge_with(&self.os, now, force, decommit);
            if decommit {
                self.detailed_stats.committed.decrease(bytes as i64);
            }
            purged += bytes;
            let keep = n.value.is_external() || n.value.id() != 0;
            let arena_bytes = n.value.size_bytes();
            n.release();
            if force && !keep && n.close() {
                self.detailed_stats
                    .committed
                    .decrease(n.value.committed_bytes() as i64);
                self.retired.unlink(slot, p);
                self.active_arenas.fetch_sub(1, Ordering::Relaxed);
                self.detailed_stats.arenas.decrease(1);
                self.detailed_stats
                    .reserved
                    .decrease(arena_bytes as i64);
            }
        }
        if purged != 0 {
            self.purged_bytes.fetch_add(purged, Ordering::Relaxed);
            self.detailed_stats
                .purged
                .fetch_add(purged as i64, Ordering::Relaxed);
        }
        purged
    }
    /// # Safety
    /// The caller must detach this owned page from every local queue first.
    #[cold]
    #[inline(never)]
    pub unsafe fn abandon_page(&self, page: *mut Page) {
        if page.is_null() {
            return;
        }
        // SAFETY: `page` is a valid initialized huge `Page`.
        unsafe { self.unlink_huge_page(page) };
        // SAFETY: caller exclusively transfers this detached page to PageState::Abandoned.
        unsafe {
            let bin = (*page).bin as usize;
            if bin >= BIN_COUNT {
                return;
            }
            (*page).owner_tid.store(0, Ordering::Release);
            (*page).owner_heap_id.store(0, Ordering::Release);
            (*page).owner_heap_ptr.store(ptr::null_mut(), Ordering::Release);
            (*page).is_abandoned = true;
            (*page).is_full = false;
            self.abandoned_pages.fetch_add(1, Ordering::Relaxed);
            self.detailed_stats.pages_abandoned.increase(1);
            let index = (*page).arena_idx as usize;
            let start = (*page).slice_start as usize;
            let _guard = self.qsbr().read_for(index);
            let node = &*self.arenas[index].load(Ordering::SeqCst);
            self.abandoned[bin].fetch_add(1, Ordering::Release);
            // After publication another owner may immediately retire the page.
            node.value.abandon(start, bin);
        }
        if self.abandoned_page_purge.load(Ordering::Relaxed) {
            self.purge(false);
        }
    }

    #[cold]
    #[inline(never)]
    pub fn try_reclaim_page(&self, bin: usize, new_owner_tid: usize) -> Option<*mut Page> {
        self.try_reclaim_page_ex(bin, new_owner_tid, 0, 0, 0)
    }

    #[cold]
    #[inline(never)]
    pub fn try_reclaim_page_ex(
        &self,
        bin: usize,
        new_owner_tid: usize,
        new_heap_id: usize,
        heap_tag: i32,
        arena_id: usize,
    ) -> Option<*mut Page> {
        if bin >= BIN_COUNT {
            return None;
        }
        if self.max_segment_reclaim.load(Ordering::Relaxed) == 0 {
            return None;
        }
        if self.abandoned[bin].load(Ordering::Acquire) == 0 {
            return None;
        }
        let _guard = self.qsbr().read_for(new_owner_tid);
        let page = self
            .arenas
            .iter()
            .find_map(|slot| {
                // SAFETY: qsbr_can_reclaim pins descriptor metadata through the atomic claim.
                let node = unsafe { slot.load(Ordering::SeqCst).as_ref() }?;
                if arena_id != 0 && node.value.id() != arena_id {
                    return None;
                }
                if arena_id == 0 && node.value.is_exclusive() {
                    return None;
                }
                node.value.reclaim_if(bin, |ptr| {
                    // SAFETY: abandoned slice bit pins the Page header until reclaimed.
                    unsafe { (*ptr.cast::<Page>().as_ptr()).heap_tag == heap_tag }
                })
            })?
            .cast::<Page>()
            .as_ptr();
        self.abandoned[bin].fetch_sub(1, Ordering::Relaxed);
        // SAFETY: exactly one owner acquired the PageState::Abandoned start bit.
        unsafe {
            if (*page).heap_tag != heap_tag {
                self.abandon_page(page);
                return None;
            }
            (*page).is_abandoned = false;
            (*page).owner_tid.store(new_owner_tid, Ordering::Release);
            (*page).owner_heap_id.store(new_heap_id, Ordering::Release);
            self.abandoned_pages.fetch_sub(1, Ordering::Relaxed);
            self.reclaimed_pages.fetch_add(1, Ordering::Relaxed);
            self.detailed_stats.pages_abandoned.decrease(1);
            self.detailed_stats
                .pages_reclaimed
                .fetch_add(1, Ordering::Relaxed);
            Some(page)
        }
    }

    #[cold]
    #[inline(never)]
    fn try_reclaim_any_page(&self, bin: usize) -> Option<*mut Page> {
        if bin >= BIN_COUNT || self.abandoned[bin].load(Ordering::Acquire) == 0 {
            return None;
        }
        let _guard = self.qsbr().read();
        let page = self
            .arenas
            .iter()
            .find_map(|slot| {
                // SAFETY: qsbr_can_reclaim pins descriptor metadata through the atomic claim.
                let node = unsafe { slot.load(Ordering::SeqCst).as_ref() }?;
                node.value.reclaim_if(bin, |_| true)
            })?
            .cast::<Page>()
            .as_ptr();
        self.abandoned[bin].fetch_sub(1, Ordering::Relaxed);
        // SAFETY: exactly one owner acquired the PageState::Abandoned start bit.
        unsafe {
            (*page).is_abandoned = false;
            self.abandoned_pages.fetch_sub(1, Ordering::Relaxed);
            self.reclaimed_pages.fetch_add(1, Ordering::Relaxed);
            self.detailed_stats.pages_abandoned.decrease(1);
            self.detailed_stats
                .pages_reclaimed
                .fetch_add(1, Ordering::Relaxed);
        }
        Some(page)
    }

    /// Drains `xthread_free` on abandoned pages and retires any that have become empty (`mi_collect(true)`).
    #[cold]
    #[inline(never)]
    pub fn collect_abandoned(&self) {
        for (bin, count) in self.abandoned.iter().enumerate() {
            let mut budget = count.load(Ordering::Acquire);
            if budget == 0 {
                continue;
            }
            let mut keep = [ptr::null_mut::<Page>(); 64];
            let mut keep_len = 0usize;
            while budget > 0 {
                budget -= 1;
                let Some(page) = self.try_reclaim_any_page(bin) else {
                    break;
                };
                // SAFETY: `page` was exclusively claimed from the abandoned set.
                let empty = unsafe {
                    Page::collect_free_raw(page);
                    (*page).used == 0
                };
                if empty {
                    // SAFETY: `page` is unlinked and empty.
                    unsafe { self.retire_page(page) };
                } else if keep_len < keep.len() {
                    keep[keep_len] = page;
                    keep_len += 1;
                } else {
                    // SAFETY: `page` is detached and still has live blocks.
                    unsafe { self.abandon_page(page) };
                    break;
                }
            }
            for &page in &keep[..keep_len] {
                // SAFETY: `page` is detached and still has live blocks.
                unsafe { self.abandon_page(page) };
            }
        }
    }

    /// Visits all abandoned pages (and optionally their live blocks) matching `heap_tag`
    /// (`-1` matches all tags).
    ///
    /// # Safety
    /// Abandoned pages must remain stable (not concurrently reclaimed/retired) during the visit.
    #[cold]
    #[inline(never)]
    pub unsafe fn visit_abandoned_blocks<F>(
        &self,
        heap_tag: i32,
        visit_blocks: bool,
        mut visitor: F,
    ) -> bool
    where
        F: FnMut(HeapAreaInfo, *mut u8) -> bool,
    {
        let _guard = self.qsbr().read();
        for slot in &self.arenas {
            // SAFETY: QSBR read guard keeps `node` live.
            let Some(node) = (unsafe { slot.load(Ordering::SeqCst).as_ref() }) else {
                continue;
            };
            for (bin, abandoned_count) in self.abandoned.iter().enumerate() {
                if abandoned_count.load(Ordering::Acquire) == 0 {
                    continue;
                }
                let mut stop = false;
                node.value.visit_abandoned_slices(bin, |ptr| {
                    if stop {
                        return;
                    }
                    let page = ptr.cast::<Page>().as_ptr();
                    // SAFETY: Caller guarantees abandoned pages remain stable during visit.
                    unsafe {
                        if !(*page).is_abandoned {
                            return;
                        }
                        if heap_tag != -1 && (*page).heap_tag != heap_tag {
                            return;
                        }
                        Page::collect_free_raw(page);
                        if (*page).used == 0 {
                            return;
                        }
                        let usable = Page::usable_block_size_raw(page);
                        let area = HeapAreaInfo {
                            blocks: (*page).start,
                            reserved: ((*page).reserved as usize).saturating_mul((*page).block_size),
                            committed: ((*page).capacity as usize).saturating_mul((*page).block_size),
                            used: (*page).used as usize,
                            block_size: usable,
                            full_block_size: (*page).block_size,
                            heap_tag: (*page).heap_tag,
                        };
                        if !visitor(area, ptr::null_mut()) {
                            stop = true;
                            return;
                        }
                        if visit_blocks {
                            for i in 0..((*page).capacity as usize) {
                                let blk = (*page).start.add(i * (*page).block_size);
                                if !(*page).is_block_in_free_lists(blk) && !visitor(area, blk) {
                                    stop = true;
                                    return;
                                }
                            }
                        }
                    }
                });
                if stop {
                    return false;
                }
            }
        }
        true
    }
}
impl<M: OsMemory> Drop for Subproc<M> {
    fn drop(&mut self) {
        if let Some(map) = self.page_map.as_mut() {
            // SAFETY: exclusive teardown after all page_map_l1_index readers have left.
            unsafe { map.release_all(&self.os) }
        } else {
            self.page_map.as_ref().drain(&self.os);
        }
        for slot in &self.arenas {
            if let Some(p) = NonNull::new(slot.load(Ordering::Relaxed)) {
                self.free_descriptor(p)
            }
        }
        self.retired.drain(self.qsbr(), |p| self.free_descriptor(p));
    }
}

pub(crate) fn slices_for_block_size(block_size: usize) -> Option<usize> {
    if block_size <= 8_192 {
        Some(1)
    } else if block_size <= 32_768 {
        Some(2)
    } else {
        let needed = block_size.checked_add(4096)?;
        let aligned = mi_core::align_up(needed, ARENA_SLICE_SIZE)?;
        let slices = aligned / ARENA_SLICE_SIZE;
        if slices <= 64 {
            Some(slices)
        } else {
            None
        }
    }
}
