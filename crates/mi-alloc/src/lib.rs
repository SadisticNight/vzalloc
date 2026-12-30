//! Lock-free concurrent v3 allocator core (`Page`, `PageMap`, `Arena`, `Subproc`, `Theap`) — Fase 4.
#![cfg_attr(not(feature = "std"), no_std)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod arena;
#[cfg(feature = "std")]
pub mod explicit;
#[cfg(feature = "std")]
pub mod global;
pub mod heap;
pub mod hw_sec;
pub mod options;
pub mod page;
pub mod page_map;
pub mod profile;
pub mod qsbr;
pub mod sanitizer;
pub mod stats;
pub mod subproc;
pub mod theap;
#[cfg(feature = "std")]
pub mod tls;

pub use arena::Arena;
#[cfg(feature = "std")]
pub use global::VzAlloc;
pub use heap::{Heap, HeapStats};
pub use mi_core::good_size;
#[cfg(feature = "std")]
pub use options::options_init_from_env;
pub use options::{
    apply_options_to_subproc, format_options_report, option_default, option_disable, option_enable,
    option_env_name, option_get, option_get_clamp, option_get_size, option_is_enabled, option_name,
    option_set, option_set_default, option_set_enabled, option_set_enabled_default,
    parse_option_str, try_consume_error_slot, try_consume_warning_slot, MiOption,
};
pub use page::{empty_page_ptr, FreeBlock, Page, RemoteFreeLine};
pub use page_map::PageMap;
pub use profile::{HeapProfiler, ProfileSample};
pub use qsbr::{QsbrDomain, QsbrGuard};
pub use stats::{AtomicMiStats, MiStats, StatCount, StatCounter};
pub use subproc::{HeapAreaInfo, Subproc, SubprocStats};
pub use theap::{SecurityError, Theap, TheapStats};

#[cfg(test)]
mod tests {
    extern crate alloc;
    extern crate std;

    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use mi_sys::{MockOsMemory, OsMemory};

    #[cfg(not(miri))]
    fn test_backend() -> mi_sys::NativeOsMemory {
        mi_sys::NativeOsMemory::new()
    }
    #[cfg(miri)]
    fn test_backend() -> MockOsMemory {
        MockOsMemory::new(4096)
    }

    use super::*;

    /// Thread-safe `MockOsMemory` wrapper assigning distinct simulated thread IDs.
    struct MockMtOs {
        inner: MockOsMemory,
        next_tid: AtomicUsize,
    }

    impl MockMtOs {
        fn new() -> Self {
            Self {
                inner: MockOsMemory::new(4096),
                next_tid: AtomicUsize::new(1),
            }
        }

        fn stats(&self) -> mi_sys::MockOsStats {
            self.inner.stats()
        }
    }

    impl OsMemory for MockMtOs {
        fn page_size(&self) -> usize {
            self.inner.page_size()
        }
        unsafe fn reserve_aligned(
            &self,
            size: usize,
            align: usize,
            commit: bool,
        ) -> Result<mi_sys::OsAllocInfo, mi_sys::OsError> {
            // SAFETY: forwarded to `MockOsMemory::reserve_aligned`.
            unsafe { self.inner.reserve_aligned(size, align, commit) }
        }
        unsafe fn free(&self, ptr: core::ptr::NonNull<u8>, size: usize, align: usize) {
            // SAFETY: forwarded to `MockOsMemory::free`.
            unsafe { self.inner.free(ptr, size, align) }
        }
        unsafe fn decommit(
            &self,
            ptr: core::ptr::NonNull<u8>,
            size: usize,
        ) -> Result<(), mi_sys::OsError> {
            // SAFETY: forwarded to `MockOsMemory::decommit`.
            unsafe { self.inner.decommit(ptr, size) }
        }
        unsafe fn recommit(
            &self,
            ptr: core::ptr::NonNull<u8>,
            size: usize,
        ) -> Result<(), mi_sys::OsError> {
            // SAFETY: forwarded to `MockOsMemory::recommit`.
            unsafe { self.inner.recommit(ptr, size) }
        }
        unsafe fn reset(
            &self,
            ptr: core::ptr::NonNull<u8>,
            size: usize,
        ) -> Result<(), mi_sys::OsError> {
            // SAFETY: forwarded to `MockOsMemory::reset`.
            unsafe { self.inner.reset(ptr, size) }
        }
        unsafe fn protect(
            &self,
            ptr: core::ptr::NonNull<u8>,
            size: usize,
            prot: mi_sys::OsProtect,
        ) -> Result<(), mi_sys::OsError> {
            // SAFETY: forwarded to `MockOsMemory::protect`.
            unsafe { self.inner.protect(ptr, size, prot) }
        }
        fn clock_now_ms(&self) -> u64 {
            self.inner.clock_now_ms()
        }
        fn fill_random(&self, buf: &mut [u8]) -> Result<(), mi_sys::OsError> {
            self.inner.fill_random(buf)
        }
        fn current_thread_id(&self) -> usize {
            self.next_tid.fetch_add(1, Ordering::Relaxed)
        }
    }

    #[derive(Copy, Clone)]
    struct SendPtr(*mut u8, usize, u8);
    // SAFETY: Ownership of the allocated block is transferred exclusively from producer to consumer.
    unsafe impl Send for SendPtr {}

    #[test]
    fn checked_remote_free_during_capacity_extension() {
        let sub = Subproc::new(MockMtOs::new());
        sub.set_secure(true);
        let mut owner = Theap::new(&sub);
        let first = owner.alloc(64);
        assert!(!first.is_null());
        let barrier = std::sync::Barrier::new(2);
        let mut live = Vec::new();
        std::thread::scope(|scope| {
            let payload = SendPtr(first, 64, 0);
            let domain = &sub;
            let gate = &barrier;
            scope.spawn(move || {
                let mut remote = Theap::new(domain);
                gate.wait();
                let SendPtr(p, _, _) = core::hint::black_box(payload);
                // SAFETY: sole ownership transferred while the Active page remains pinned.
                unsafe { remote.try_dealloc(p).unwrap() }
            });
            barrier.wait();
            for _ in 0..192 {
                let p = owner.alloc(64);
                assert!(!p.is_null());
                live.push(p);
            }
        });
        for p in live {
            // SAFETY: the Active page owns each outstanding block exactly once.
            unsafe { owner.dealloc(p) }
        }
        owner.collect(true);
        assert_eq!(sub.stats().active_pages, 0);
    }

    #[test]
    fn remote_fan_in_during_owner_exit() {
        let sub = Subproc::new(MockMtOs::new());
        let bin = mi_core::bin_from_size(if cfg!(feature = "debug-full") {
            4096 + mi_core::PADDING_CANARY_SIZE
        } else {
            4096
        });
        for secure in [false, true] {
            sub.set_secure(secure);
            let mut owner = Theap::new(&sub);
            let mut batches: [Vec<SendPtr>; 4] = core::array::from_fn(|_| Vec::new());
            for i in 0..48 {
                let p = owner.alloc(4096);
                assert!(!p.is_null());
                // SAFETY: this Active block has at least 4096 writable bytes.
                unsafe { p.write(i as u8) }
                batches[i % 4].push(SendPtr(p, 4096, i as u8));
            }
            let pages = sub.stats().active_pages;
            assert!(pages > 1);
            let barrier = std::sync::Barrier::new(5);
            std::thread::scope(|scope| {
                for batch in batches {
                    let gate = &barrier;
                    let domain = &sub;
                    scope.spawn(move || {
                        let mut remote = Theap::new(domain);
                        gate.wait();
                        for SendPtr(p, _, tag) in batch {
                            // SAFETY: a live block pins its Active, Full or Abandoned page.
                            unsafe {
                                assert_eq!(*p, tag);
                                remote.try_dealloc(p).unwrap();
                            }
                        }
                    });
                }
                barrier.wait();
                drop(owner);
            });
            let expected_abandoned = sub.stats().abandoned_pages;
            assert!(expected_abandoned <= pages);
            let reclaimer = Theap::new(&sub);
            let mut seen = std::collections::BTreeSet::new();
            while let Some(page) = sub.try_reclaim_page(bin, reclaimer.stats().tid) {
                assert!(seen.insert(page.addr()));
                // SAFETY: all producers joined and this Abandoned page was detached exclusively.
                unsafe {
                    Page::collect_free_raw(page);
                    assert_eq!((*page).used, 0);
                    let capacity = (*page).capacity;
                    let mut blocks = std::collections::BTreeSet::new();
                    for _ in 0..capacity {
                        let p = Page::alloc_fast_raw(page);
                        assert!(Page::in_bounds_raw(page, p.addr()));
                        assert!(blocks.insert(p.addr()));
                    }
                    assert!(Page::alloc_fast_raw(page).is_null());
                    // No live pointers escape this isolated page, as in Theap::destroy.
                    sub.retire_page(page);
                }
            }
            assert_eq!(seen.len(), expected_abandoned);
            sub.purge(true);
            assert_eq!(sub.stats().active_pages, 0);
            assert_eq!(sub.stats().active_arenas, 0);
        }
    }

    #[test]
    fn independent_deadlines_for_adjacent_and_reused_slices() {
        let os = MockOsMemory::new(4096);
        // SAFETY: bitmap_range_valid covers the reservation until exclusive release.
        let arena = unsafe { Arena::new(&os, 64, false) }.unwrap();
        let bytes = mi_core::ARENA_SLICE_SIZE;
        let (a, _, _) = arena.alloc_slices(&os, 1).unwrap();
        let (b, _, _) = arena.alloc_slices(&os, 1).unwrap();
        arena.free_slices_range(a, 1, 100, 10);
        arena.free_slices_range(b, 1, 109, 10);
        assert_eq!(arena.try_purge(&os, 110, false), bytes);
        assert_eq!(arena.committed_bytes(), bytes);
        let (again, _, clean) = arena.alloc_slices(&os, 1).unwrap();
        assert_eq!(again, a);
        assert!(clean);
        arena.free_slices_range(a, 1, 111, 10);
        assert_eq!(arena.try_purge(&os, 118, false), 0);
        assert_eq!(arena.try_purge(&os, 119, false), bytes);
        assert_eq!(arena.try_purge(&os, 120, false), 0);
        assert_eq!(arena.try_purge(&os, 120, true), bytes);
        assert_eq!(arena.committed_bytes(), 0);
        // SAFETY: all bitmap_range_valid spans have returned to the arena.
        unsafe { arena.release(&os) }
    }

    #[test]
    fn simultaneous_reclaimers_take_distinct_abandoned_pages() {
        let sub = Subproc::new(MockMtOs::new());
        let bin = mi_core::bin_from_size(65536);
        let mut pages = std::collections::BTreeSet::new();
        for _ in 0..8 {
            let page = sub.alloc_fresh_page(bin, 65536, 1).unwrap();
            assert!(pages.insert(page.addr()));
            // SAFETY: empty, detached Active page has no links in a local heap.
            unsafe { sub.abandon_page(page) }
        }
        let gate = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (2..10).map(|id| {
                let sub = &sub;
                let gate = &gate;
                scope.spawn(move || {
                    gate.wait();
                    let p = sub.try_reclaim_page(bin, id).expect("one claim per page");
                    let addr = p.addr();
                    // SAFETY: atomic Abandoned claim transferred this empty page exclusively.
                    unsafe {
                        assert_eq!((*p).owner_tid.load(Ordering::Acquire), id);
                        sub.retire_page(p);
                    }
                    addr
                })
            }).collect();
            for handle in handles {
                assert!(pages.remove(&handle.join().unwrap()));
            }
        });
        assert!(pages.is_empty());
        assert_eq!(sub.stats().abandoned_pages, 0);
        assert_eq!(sub.stats().reclaimed_pages, 8);
        sub.purge(true);
        assert_eq!(sub.stats().active_arenas, 0);
    }

    #[test]
    fn concurrent_forced_trim_and_republication() {
        let sub = Subproc::new(MockMtOs::new());
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for id in 1..=4u8 {
                let sub = &sub;
                let barrier = &barrier;
                scope.spawn(move || {
                    let mut heap = Theap::new(sub);
                    for _ in 0..if cfg!(miri) { 2 } else { 32 } {
                        barrier.wait();
                        let p = heap.alloc(65536);
                        assert!(!p.is_null());
                        // SAFETY: each bitmap_range_valid span stays pinned until its owner frees it.
                        unsafe {
                            p.write(id);
                            sub.purge(true);
                            assert_ne!(sub.stats().active_arenas, usize::MAX);
                            let stats = sub.detailed_stats();
                            assert!(stats.arenas.current >= 0 && stats.reserved.current >= 0);
                            assert_eq!(*p, id);
                            heap.dealloc(p);
                        }
                        heap.collect(true);
                    }
                });
            }
        });
        sub.purge(true);
        assert_eq!(sub.stats().active_pages, 0);
        assert_eq!(sub.stats().active_arenas, 0);
    }

    #[test]
    fn sparse_direct_map_and_grace_period() {
        let os = MockOsMemory::new(4096);
        let mut map = PageMap::new();
        let step = mi_core::PAGE_MAP_L1_SPAN as u64;
        let slice = mi_core::ARENA_SLICE_SIZE as u64;
        let marker = empty_page_ptr();
        for i in 1..=66 {
            let addr = i * step - slice;
            // SAFETY: page_map_l1_index bounds these disjoint pairs. Marker is never dereferenced.
            unsafe {
                assert!(map.set_range(&os, addr, 2, marker));
            }
        }
        let guard = map.domain.enter().unwrap();
        for i in 1..=66 {
            let addr = i * step - slice;
            assert_eq!(map.lookup(addr), marker);
            assert_eq!(map.lookup(addr + slice), marker);
            // SAFETY: same two page_map_l1_index entries mapped above.
            unsafe {
                assert!(map.set_range(&os, addr, 2, core::ptr::null_mut()));
            }
        }
        let regions = os.stats().active_regions;
        map.trim(&os);
        assert_eq!(os.stats().active_regions, regions);
        drop(guard);
        map.drain(&os);
        assert_eq!(os.stats().active_regions, 1);
        // SAFETY: exclusive teardown after qsbr_can_reclaim.
        unsafe {
            map.release_all(&os);
        }
        assert_eq!(os.stats().active_regions, 0);
    }

    #[test]
    fn delayed_full_page_and_automatic_retirement() {
        let sub = Subproc::new(MockOsMemory::new(4096));
        sub.set_purge_delay_ms(0);
        let mut owner = Theap::new(&sub);
        let mut remote = Theap::new(&sub);
        let first = owner.alloc(65536);
        let second = owner.alloc(65536);
        assert!(!first.is_null() && !second.is_null());
        // SAFETY: live single-block pages from the same page_map_l1_index domain.
        unsafe {
            remote.dealloc(first);
        }
        assert_eq!(owner.alloc(65536), first);
        assert_eq!(sub.stats().active_pages, 2);
        // SAFETY: both blocks were allocated again or remain live in the Active queue.
        unsafe {
            owner.dealloc(first);
            owner.dealloc(second);
        }
        for _ in 0..200 {
            let p = owner.alloc(16384);
            assert!(!p.is_null());
            // SAFETY: live Active page allocation.
            unsafe {
                owner.dealloc(p);
            }
        }
        assert!(sub.lookup_page(first.addr() as u64).is_null());
        assert!(sub.stats().purged_bytes > 0);
        let guard = sub.qsbr().enter().unwrap();
        owner.collect(true);
        assert_eq!(sub.stats().active_arenas, 0);
        let before = sub.os().stats().active_regions;
        drop(guard);
        sub.purge(false);
        // A descriptor, its bitmap allocation, the arena and the table all retire.
        assert!(sub.os().stats().active_regions + 4 <= before);
    }

    #[test]
    fn zero_growth_after_warmup() {
        let os = MockOsMemory::new(4096);
        let mut heap = Heap::new(os);
        let sizes = [8usize, 16, 32, 64, 128, 256, 512, 1024, 4096];

        let mut live = Vec::with_capacity(sizes.len() * 8);
        for _ in 0..8 {
            for &sz in &sizes {
                let p = heap.alloc(sz);
                assert!(!p.is_null(), "warmup alloc failed for size {sz}");
                live.push(p);
            }
        }
        for p in live.drain(..) {
            // SAFETY: `p` was allocated by `heap` above and not yet freed.
            unsafe {
                heap.dealloc(p);
            }
        }

        let warmup_heap = heap.stats();
        let warmup_os = heap.os().stats();
        assert!(warmup_heap.active_arenas >= 1);
        assert!(warmup_heap.active_pages >= sizes.len());

        // Miri checks pointer invariants on a shorter trace. Release exercises all 100,000 cycles.
        for i in 0..if cfg!(miri) { 128 } else { 100_000usize } {
            let sz = sizes[i % sizes.len()];
            let p = heap.alloc(sz);
            assert!(!p.is_null());
            // SAFETY: `p` is a live allocation of at least `sz` writable bytes.
            unsafe {
                p.write((i & 0xFF) as u8);
                heap.dealloc(p);
            }
        }

        let after_heap = heap.stats();
        let after_os = heap.os().stats();
        assert_eq!(after_heap.active_arenas, warmup_heap.active_arenas);
        assert_eq!(after_heap.active_pages, warmup_heap.active_pages);
        assert_eq!(after_os.reserved_bytes, warmup_os.reserved_bytes);
        assert_eq!(after_os.active_regions, warmup_os.active_regions);
    }

    #[test]
    fn boundary_sizes_and_extreme_alignments() {
        let mut heap = Heap::new(MockOsMemory::new(4096));
        let sizes = [0usize, 1, 8, 9, 16, 24, 64, 65, 1024, 1025, 4096, 16_384];
        let aligns = [1usize, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096];

        let mut ptrs: Vec<(*mut u8, usize, u8)> = Vec::new();
        let mut tag = 1u8;
        for &sz in &sizes {
            for &al in &aligns {
                let p = heap.alloc_aligned(sz, al);
                assert!(!p.is_null(), "alloc_aligned({sz}, {al}) returned null");
                assert_eq!(p.addr() % al, 0, "misaligned for ({sz}, {al})");
                if sz > 0 {
                    // SAFETY: `p` owns `sz` writable bytes.
                    unsafe {
                        p.write_bytes(tag, sz);
                    }
                }
                ptrs.push((p, sz, tag));
                tag = tag.wrapping_add(1).max(1);
            }
        }

        for &(p, sz, expected) in &ptrs {
            if sz > 0 {
                // SAFETY: `p` is still live and initialized with `expected`.
                unsafe {
                    let slice = core::slice::from_raw_parts(p, sz);
                    assert_eq!(slice, alloc::vec![expected; slice.len()]);
                }
            }
        }
        for (p, _, _) in ptrs {
            // SAFETY: `p` was allocated by `heap` above and not yet freed.
            unsafe {
                heap.dealloc(p);
            }
        }
        assert!(heap.alloc_aligned(16, 0).is_null());
        assert!(heap.alloc_aligned(16, 3).is_null());
    }

    #[test]
    fn page_full_unfull_and_reuse() {
        let mut heap = Heap::new(MockOsMemory::new(4096));
        let mut first_page_ptrs = Vec::new();
        for _ in 0..16 {
            let p = heap.alloc(4096);
            assert!(!p.is_null());
            first_page_ptrs.push(p);
        }
        assert_eq!(heap.stats().active_pages, 2);

        for p in first_page_ptrs {
            // SAFETY: `p` was allocated by `heap` above and not yet freed.
            unsafe {
                heap.dealloc(p);
            }
        }
        let pages_before = heap.stats().active_pages;
        for _ in 0..16 {
            let p = heap.alloc(4096);
            assert!(!p.is_null());
            // SAFETY: `p` was just allocated by `heap`.
            unsafe {
                heap.dealloc(p);
            }
        }
        assert_eq!(heap.stats().active_pages, pages_before);
    }

    #[test]
    fn native_os_heap_smoke_and_drop_no_leaks() {
        let mut heap = Heap::new(test_backend());
        let mut ptrs = Vec::new();
        for sz in [8usize, 24, 64, 256, 1024, 4096] {
            let p = heap.alloc(sz);
            assert!(!p.is_null());
            // SAFETY: `p` owns `sz` writable bytes.
            unsafe {
                p.write_bytes(0x5A, sz);
                assert_eq!(*p, 0x5A);
            }
            ptrs.push(p);
        }
        for p in ptrs {
            // SAFETY: `p` was allocated by `heap` above and not yet freed.
            unsafe {
                heap.dealloc(p);
            }
        }
    }

    #[test]
    fn producer_consumer_cross_thread_stress() {
        let subproc = Arc::new(Subproc::new(MockMtOs::new()));
        let (tx, rx) = mpsc::sync_channel::<SendPtr>(128);
        let total_ops = if cfg!(miri) { 160 } else { 20_000usize };

        let sub_prod = Arc::clone(&subproc);
        let producer = std::thread::spawn(move || {
            let mut heap = Theap::new(&sub_prod);
            let sizes = [8usize, 32, 64, 128, 512, 1024, 4096];
            for i in 0..total_ops {
                let sz = sizes[i % sizes.len()];
                let tag = ((i % 251) + 1) as u8;
                let p = heap.alloc(sz);
                assert!(!p.is_null(), "producer alloc failed at {i}");
                // SAFETY: `p` owns `sz` writable bytes.
                unsafe {
                    p.write_bytes(tag, sz);
                }
                tx.send(SendPtr(p, sz, tag)).expect("send ptr");
            }
        });

        let sub_cons = Arc::clone(&subproc);
        let consumer = std::thread::spawn(move || {
            let mut heap = Theap::new(&sub_cons);
            let mut freed = 0usize;
            while let Ok(SendPtr(p, sz, tag)) = rx.recv() {
                // SAFETY: `p` was initialized by producer with `tag` across `sz` bytes and is now
                // exclusively owned by consumer until freed via `heap.dealloc`.
                unsafe {
                    let slice = core::slice::from_raw_parts(p, sz);
                    assert_eq!(slice, alloc::vec![tag; slice.len()]);
                    heap.dealloc(p);
                }
                freed += 1;
            }
            assert_eq!(freed, total_ops);
            assert_eq!(heap.stats().total_remote_frees, total_ops);
        });

        producer.join().expect("producer join");
        consumer.join().expect("consumer join");

        let sub = Arc::try_unwrap(subproc).unwrap_or_else(|_| panic!("subproc still shared"));
        let os_stats = sub.os().stats();
        assert!(os_stats.active_regions > 0);
        drop(sub);
    }

    #[test]
    fn abandoned_pages_reclaimed_on_thread_exit() {
        let subproc = Arc::new(Subproc::new(MockMtOs::new()));
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let mut live_ptrs = Vec::new();

        let mut handles = Vec::new();
        for t in 0..4usize {
            let sub = Arc::clone(&subproc);
            let bar = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let mut heap = Theap::new(&sub);
                let mut out = Vec::new();
                for i in 0..16usize {
                    let p = heap.alloc(64);
                    assert!(!p.is_null());
                    // SAFETY: `p` owns 64 writable bytes.
                    unsafe {
                        p.write_bytes((t + i + 1) as u8, 64);
                    }
                    out.push(SendPtr(p, 64, (t + i + 1) as u8));
                }
                // Hold all 4 threads' pages simultaneously before any thread exits & abandons.
                bar.wait();
                out
            }));
        }

        for h in handles {
            live_ptrs.extend(h.join().expect("worker join"));
        }

        let after_abandon = subproc.stats();
        assert!(
            after_abandon.abandoned_pages >= 4,
            "expected >= 4 abandoned pages, got {}",
            after_abandon.abandoned_pages
        );

        let mut main_heap = Theap::new(&subproc);
        for SendPtr(p, sz, tag) in live_ptrs {
            // SAFETY: `p` is live and exclusively owned here.
            unsafe {
                let slice = core::slice::from_raw_parts(p, sz);
                assert_eq!(slice, alloc::vec![tag; slice.len()]);
                main_heap.dealloc(p);
            }
        }

        // Reclaim abandoned 64 B pages on subsequent allocations.
        for _ in 0..64 {
            let p = main_heap.alloc(64);
            assert!(!p.is_null());
            // SAFETY: `p` was just allocated by `main_heap`.
            unsafe {
                main_heap.dealloc(p);
            }
        }
        assert!(subproc.stats().reclaimed_pages > 0);
        drop(main_heap);

        let sub = Arc::try_unwrap(subproc).unwrap_or_else(|_| panic!("subproc still shared"));
        drop(sub);
    }

    #[cfg(feature = "std")]
    #[test]
    fn tls_thread_exit_abandons_and_reclaims() {
        let mut handles = Vec::new();
        for _ in 0..4 {
            handles.push(std::thread::spawn(|| {
                let p = tls::tls_alloc(128);
                assert!(!p.is_null());
                // SAFETY: `p` owns 128 writable bytes.
                unsafe {
                    p.write_bytes(0xCC, 128);
                }
                SendPtr(p, 128, 0xCC)
            }));
        }

        let mut ptrs = Vec::new();
        for h in handles {
            ptrs.push(h.join().expect("tls worker join"));
        }

        assert!(tls::global_subproc_stats().abandoned_pages >= 1);

        for SendPtr(p, sz, tag) in ptrs {
            // SAFETY: `p` is a live TLS allocation from `NATIVE_SUBPROC`.
            unsafe {
                let slice = core::slice::from_raw_parts(p, sz);
                assert_eq!(slice, alloc::vec![tag; slice.len()]);
                tls::tls_dealloc(p);
            }
        }

        let reclaimed = tls::tls_alloc(128);
        assert!(!reclaimed.is_null());
        // SAFETY: `reclaimed` was just allocated via `tls_alloc`.
        unsafe {
            tls::tls_dealloc(reclaimed);
        }
        let _ = tls::tls_collect(true);
    }

    #[test]
    fn peak_and_high_water_purge_recovery() {
        let os = MockMtOs::new();
        let subproc = Subproc::new(os);
        subproc.set_purge_delay_ms(10);

        let mut heap = Theap::new(&subproc);
        let mut live: Vec<*mut u8> = Vec::new();

        // Generate a >= 64 MiB temporary spike:
        // - 512 x 64 KiB arena-backed blocks (each takes 2 slices = 128 KiB -> 16 arenas = 64 MiB)
        // - 4 x 4 MiB huge blocks (16 MiB)
        for _ in 0..512 {
            let p = heap.alloc(64 * 1024);
            assert!(!p.is_null());
            live.push(p);
        }
        for _ in 0..4 {
            let p = heap.alloc(4 * 1024 * 1024);
            assert!(!p.is_null());
            live.push(p);
        }
        assert!(subproc.os().stats().committed_bytes >= 64 * 1024 * 1024);

        for p in live.drain(..) {
            // SAFETY: `p` was allocated by `heap` above and not yet freed.
            unsafe {
                heap.dealloc(p);
            }
        }
        assert_eq!(subproc.stats().huge_alloc_bytes, 0);

        // Retire empty pages without forcing purge: delayed purge must wait for 10 ms.
        let before_delay = heap.collect(false);
        assert_eq!(before_delay, 0);

        // Advance simulated clock past `purge_delay_ms` (10 ms) and trigger purge.
        subproc.os().inner.advance_clock_ms(15);
        let purged = subproc.purge(false);
        assert!(purged >= 32 * 1024 * 1024);
        assert!(
            subproc.os().stats().committed_bytes <= 4 * 1024 * 1024,
            "committed bytes {} did not drop below 4 MiB threshold",
            subproc.os().stats().committed_bytes
        );

        // Re-allocate after purge to verify transparent recommit works cleanly.
        let p2 = heap.alloc(64 * 1024);
        assert!(!p2.is_null());
        // SAFETY: `p2` owns `64 * 1024` writable bytes.
        unsafe {
            p2.write_bytes(0x77, 64 * 1024);
            assert_eq!(*p2, 0x77);
            heap.dealloc(p2);
        }

        // Verify high-water mark forces immediate purge on retire when exceeded (128 KiB > 64 KiB).
        subproc.set_high_water_mark(64 * 1024);
        let forced_purged_before = subproc.stats().purged_bytes;
        let _ = heap.collect(false);
        assert!(subproc.stats().purged_bytes > forced_purged_before);
    }

    #[test]
    fn large_and_huge_allocations_and_alignments() {
        // 1. Mock backend: medium, large, huge, and extreme alignments > 4096.
        {
            let subproc = Subproc::new(MockMtOs::new());
            let mut heap = Theap::new(&subproc);

            let cases = [
                (64 * 1024, 64),
                (128 * 1024, 64),
                (256 * 1024, 64),
                (512 * 1024, 64),
                (2 * 1024 * 1024, 64),
                (8 * 1024 * 1024, 4096),
                (16 * 1024, 8192),
                (32 * 1024, 65_536),
            ];
            let mut ptrs = Vec::new();
            for (idx, &(sz, al)) in cases.iter().enumerate() {
                let p = heap.alloc_aligned(sz, al);
                assert!(!p.is_null(), "failed ({sz}, {al})");
                assert_eq!(p.addr() % al, 0, "misaligned ({sz}, {al})");
                // SAFETY: `p` owns `sz` writable bytes.
                unsafe {
                    p.write_bytes((idx + 1) as u8, sz);
                }
                ptrs.push((p, sz, (idx + 1) as u8));
            }
            assert!(subproc.stats().huge_alloc_bytes > 0);
            for (p, sz, tag) in ptrs {
                // SAFETY: `p` is live and filled with `tag`.
                unsafe {
                    assert_eq!(*p, tag);
                    assert_eq!(*p.add(sz - 1), tag);
                    heap.dealloc(p);
                }
            }
            assert_eq!(subproc.stats().huge_alloc_bytes, 0);
        }

        // 2. Native OS backend: 2 MiB huge allocation + 8 KiB aligned allocation.
        let subproc = Subproc::new(test_backend());
        let mut heap = Theap::new(&subproc);
        let huge = heap.alloc(2 * 1024 * 1024);
        assert!(!huge.is_null());
        let over = heap.alloc_aligned(4096, 8192);
        assert!(!over.is_null());
        assert_eq!(over.addr() % 8192, 0);
        // SAFETY: `huge` and `over` are live allocations from `heap`.
        unsafe {
            huge.write_bytes(0xAB, 2 * 1024 * 1024);
            assert_eq!(*huge, 0xAB);
            over.write_bytes(0xCD, 4096);
            assert_eq!(*over, 0xCD);
            heap.dealloc(huge);
            heap.dealloc(over);
        }
        assert_eq!(subproc.stats().huge_alloc_bytes, 0);
    }

    #[test]
    fn zero_aware_alloc_zeroed() {
        let subproc = Subproc::new(MockMtOs::new());
        let mut heap = Theap::new(&subproc);

        // Fresh clean page: `alloc_zeroed` must return zeroed memory without full memset.
        let mut ptrs = Vec::new();
        for _ in 0..8 {
            let p = heap.alloc_zeroed(64);
            assert!(!p.is_null());
            // SAFETY: `p` owns 64 writable zero-initialized bytes.
            unsafe {
                let slice = core::slice::from_raw_parts_mut(p, 64);
                assert_eq!(slice, alloc::vec![0; slice.len()]);
                slice.fill(0xDD);
            }
            ptrs.push(p);
        }

        // Return dirty blocks, then re-allocate via `alloc_zeroed`: must still be 0!
        for p in ptrs {
            // SAFETY: `p` was allocated by `heap`.
            unsafe {
                heap.dealloc(p);
            }
        }
        for _ in 0..8 {
            let p = heap.alloc_zeroed(64);
            assert!(!p.is_null());
            // SAFETY: `p` owns 64 writable zero-initialized bytes.
            unsafe {
                let slice = core::slice::from_raw_parts(p, 64);
                assert_eq!(slice, alloc::vec![0; slice.len()]);
                heap.dealloc(p);
            }
        }
    }

    #[test]
    fn alloc_aligned_at_arbitrary_offsets() {
        let subproc = Subproc::new(MockMtOs::new());
        let mut heap = Theap::new(&subproc);

        let cases = [
            (64usize, 16usize, 7usize),
            (128, 64, 13),
            (512, 256, 32),
            (4096, 4096, 100),
            (16_384, 65_536, 128),
        ];
        for (sz, align, offset) in cases {
            let p = heap.alloc_aligned_at(sz, align, offset);
            assert!(
                !p.is_null(),
                "alloc_aligned_at({sz}, {align}, {offset}) null"
            );
            assert_eq!(
                (p.addr() + offset) % align,
                0,
                "(addr + {offset}) % {align} != 0"
            );
            // SAFETY: `p` owns `sz` writable bytes.
            unsafe {
                p.write_bytes(0x3C, sz);
                assert_eq!(*p.add(sz - 1), 0x3C);
                heap.dealloc(p);
            }
        }
    }

    #[test]
    fn first_class_heap_destroy_delete_and_visit_blocks() {
        let subproc = Subproc::new(MockMtOs::new());

        // 1. `visit_blocks` + `destroy` (bulk page retirement).
        {
            let mut h1 = Theap::new(&subproc);
            for sz in [32usize, 128, 512] {
                let p = h1.alloc(sz);
                assert!(!p.is_null());
            }
            let mut visited_pages = 0usize;
            let count = h1.visit_blocks(|start, bsize| {
                assert!(!start.is_null());
                assert!(bsize >= 32);
                visited_pages += 1;
                true
            });
            assert_eq!(count, 3);
            assert_eq!(visited_pages, 3);

            // SAFETY: No pointers from `h1` are dereferenced after `destroy`.
            unsafe {
                h1.destroy();
            }
            assert_eq!(subproc.stats().active_pages, 0);
            assert!(subproc.stats().purged_bytes > 0);
        }

        // 2. `delete` (abandons pages without invalidating live blocks).
        let mut h2 = Theap::new(&subproc);
        let p = h2.alloc(64);
        assert!(!p.is_null());
        // SAFETY: `p` owns 64 writable bytes.
        unsafe {
            p.write_bytes(0x91, 64);
        }
        h2.delete();
        assert_eq!(subproc.stats().abandoned_pages, 1);

        let mut h3 = Theap::new(&subproc);
        // SAFETY: `p` is still valid until freed.
        unsafe {
            assert_eq!(*p, 0x91);
            h3.dealloc(p);
        }
    }

    #[test]
    fn qsbr_epoch_reclamation() {
        let qsbr = QsbrDomain::new();
        let guard = qsbr.enter().expect("qsbr slot");
        let e2 = qsbr.advance_epoch();
        // While `guard` holds epoch 1, items retired at epoch 1 cannot be reclaimed.
        assert!(!qsbr.can_reclaim(1));
        drop(guard);
        // After quiescence, epoch 1 is reclaimable (`min_active == e2 > 1`).
        assert!(qsbr.can_reclaim(1));
        assert!(!qsbr.can_reclaim(e2));
    }

    #[test]
    fn lazy_arena_reserve_commits_on_demand() {
        let os = MockMtOs::new();
        // Reserve a 32 MiB (512-slice) arena lazily (`commit_eager = false`).
        // SAFETY: Released below via `arena.release(&os)`.
        let arena = unsafe { Arena::new(&os, 512, false) }.expect("lazy 32 MiB arena");
        assert_eq!(arena.free_slices(), 512);
        assert_eq!(arena.committed_bytes(), 0);

        let (s1, _ptr1, is_zero1) = arena.alloc_slices(&os, 2).expect("alloc 2 slices");
        assert_eq!(s1, 0);
        assert!(is_zero1);
        assert_eq!(arena.committed_bytes(), 2 * mi_core::ARENA_SLICE_SIZE);
        assert_eq!(arena.free_slices(), 510);

        // SAFETY: `arena` was created with `&os`.
        unsafe {
            arena.release(&os);
        }
        assert_eq!(os.stats().active_regions, 0);
    }

    #[test]
    fn secure_freelist_encoding_and_double_free_detection() {
        let subproc = Subproc::new(MockMtOs::new());
        subproc.set_secure(true);
        assert!(subproc.is_secure());

        let mut heap = Theap::new(&subproc);
        let p1 = heap.alloc(64);
        let p2 = heap.alloc(64);
        assert!(!p1.is_null());
        assert!(!p2.is_null());

        let page = subproc.lookup_page(p1.addr() as u64);
        assert!(!page.is_null());
        // SAFETY: `page` is owned by `heap` and initialized in secure mode.
        unsafe {
            assert!((*page).is_secure);
            assert_ne!((*page).keys, [0, 0]);
        }

        // SAFETY: `p1` and `p2` are live blocks allocated from `heap`.
        unsafe {
            assert_eq!(heap.try_dealloc(p1), Ok(()));
            // Second free of `p1` must be rejected as `DoubleFree`.
            assert_eq!(heap.try_dealloc(p1), Err(SecurityError::DoubleFree));
            // Unaligned interior pointer must be rejected as `InvalidPointer`.
            assert_eq!(
                heap.try_dealloc(p2.add(8)),
                Err(SecurityError::InvalidPointer)
            );
            assert_eq!(heap.try_dealloc(p2), Ok(()));
        }
    }

    #[test]
    fn sample_guarded_alloc_protects_guard_page_and_frees_cleanly() {
        let subproc = Subproc::new(MockMtOs::new());
        subproc.set_guarded_sample_rate(1);
        let mut heap = Theap::new(&subproc);

        let p = heap.alloc(128);
        assert!(!p.is_null());
        assert_eq!(subproc.stats().guarded_allocs, 1);
        assert_eq!(subproc.os().stats().protect_calls, 1);

        let page = subproc.lookup_page(p.addr() as u64);
        assert!(!page.is_null());
        // SAFETY: `page` is a live guarded page.
        unsafe {
            assert!((*page).is_guarded);
            p.write_bytes(0x5A, 128);
            assert_eq!(*p, 0x5A);
            assert_eq!(heap.try_dealloc(p), Ok(()));
        }
        // `free_huge_page` restores `ReadWrite` on the guard page before `free`.
        assert_eq!(subproc.os().stats().protect_calls, 2);
        assert_eq!(subproc.stats().huge_alloc_bytes, 0);
    }

    #[test]
    fn hw_sec_mte_and_pac_roundtrip() {
        let _ = hw_sec::mte_supported();
        let _ = hw_sec::pac_supported();

        let addr = 0x0000_7FFF_1234_5678usize;
        let tagged = hw_sec::mte_tag_addr(addr, 0xB);
        assert_eq!(hw_sec::mte_strip_tag(tagged), addr);

        let key = 0xCAFE_BABE_1234_5678u64;
        let modifier = 0x40usize;
        let signed = hw_sec::pac_sign_addr(addr, modifier, key);
        assert_eq!(hw_sec::pac_auth_addr(signed, modifier, key), Some(addr));
        assert_eq!(hw_sec::pac_auth_addr(signed ^ 0x100, modifier, key), None);
        assert_eq!(hw_sec::pac_auth_addr(signed, modifier + 8, key), None);
    }

    #[test]
    fn pages_direct_populates_odd_word_sizes_under_align2w() {
        let mut heap = Heap::new(MockOsMemory::new(4096));
        for size in [17usize, 24, 33, 40, 49, 56] {
            let p = heap.alloc(size);
            assert!(!p.is_null());
            // SAFETY: `p` was allocated by `heap` and is live.
            unsafe { heap.dealloc(p) };
        }
        assert!(heap.has_direct_page(24));
        assert!(heap.has_direct_page(40));
        assert!(heap.has_direct_page(56));
        for size in [24usize, 40, 56] {
            let p = heap.alloc(size);
            assert!(!p.is_null());
            // SAFETY: `p` was allocated by `heap` and is live.
            unsafe { heap.dealloc(p) };
        }

        let subproc = Subproc::new(MockMtOs::new());
        let mut theap = Theap::new(&subproc);
        for size in [17usize, 24, 33, 40, 49, 56] {
            let p = theap.alloc(size);
            assert!(!p.is_null());
            // SAFETY: `p` was allocated from `subproc` via `theap` and is live.
            unsafe { theap.dealloc(p) };
        }
        #[cfg(not(feature = "debug-full"))]
        {
            assert!(theap.has_direct_page(24));
            assert!(theap.has_direct_page(40));
            assert!(theap.has_direct_page(56));
        }
        for size in [24usize, 40, 56] {
            let p = theap.alloc(size);
            assert!(!p.is_null());
            // SAFETY: `p` was allocated from `subproc` via `theap` and is live.
            unsafe { theap.dealloc(p) };
        }
    }

    #[test]
    fn options_get_set_clamp_and_env_parsing() {
        assert_eq!(
            option_env_name(MiOption::PurgeDelay),
            "MIMALLOC_PURGE_DELAY"
        );
        assert_eq!(option_default(MiOption::PurgeDelay), 10);
        assert_eq!(option_default(MiOption::PurgeDecommits), 1);

        assert_eq!(parse_option_str("true"), Some(1));
        assert_eq!(parse_option_str("  YES "), Some(1));
        assert_eq!(parse_option_str("off"), Some(0));
        assert_eq!(parse_option_str("250"), Some(250));
        assert_eq!(parse_option_str(" -5 "), Some(-5));
        assert_eq!(parse_option_str("invalid"), None);

        option_set(MiOption::PurgeDelay, 50);
        assert_eq!(option_get(MiOption::PurgeDelay), 50);
        assert_eq!(option_get_clamp(MiOption::PurgeDelay, 0, 20), 20);

        option_enable(MiOption::Secure);
        assert!(option_is_enabled(MiOption::Secure));

        let subproc = Subproc::new(MockMtOs::new());
        option_set(MiOption::ProfileSamplePeriod, 1024);
        apply_options_to_subproc(&subproc);
        assert!(subproc.is_secure());
        assert_eq!(subproc.profiler().sample_period(), 1024);

        option_disable(MiOption::Secure);
        option_set(MiOption::ProfileSamplePeriod, 0);
        option_set(MiOption::PurgeDelay, 10);
    }

    #[test]
    fn local_stats_and_remote_publication() {
        let sp = Subproc::new(MockMtOs::new());
        let mut owner = Theap::new(&sp);
        let mut other = Theap::new(&sp);
        let a = owner.alloc(64);
        let b = owner.alloc_zeroed(64);
        let c = owner.alloc(64);
        assert!(!a.is_null() && !b.is_null() && !c.is_null());
        owner.flush_stats();
        let stats = sp.detailed_stats();
        assert_eq!(stats.threads.current, 2);
        let expected_normal = if cfg!(feature = "debug-full") { 240 } else { 192 };
        assert_eq!(stats.malloc_normal.current, expected_normal);
        assert!(stats.committed.current > 0);
        // SAFETY: all three live bin_from_size blocks belong to this subproc.
        unsafe {
            owner.dealloc(a);
            other.dealloc(b);
            other.try_dealloc(c).unwrap();
        }
        drop(other);
        owner.collect(true);
        drop(owner);
        let stats = sp.detailed_stats();
        assert_eq!(stats.threads.current, 0);
        assert_eq!(stats.malloc_normal.current, 0);
        let bin_req = if cfg!(feature = "debug-full") {
            64 + mi_core::PADDING_CANARY_SIZE
        } else {
            64
        };
        assert_eq!(stats.malloc_bins[mi_core::bin_from_size(bin_req)].total, expected_normal);
        assert_eq!(stats.committed.current, 0);
    }

    #[test]
    fn eager_reset_keeps_commit_and_dirty_state() {
        let sp = Subproc::new(MockMtOs::new());
        sp.set_eager_commit(true);
        sp.set_purge_decommits(false);
        sp.set_purge_delay_ms(0);
        let mut heap = Theap::new(&sp);
        let a = heap.alloc(64);
        assert!(!a.is_null());
        let committed = sp.detailed_stats().committed.current;
        assert_eq!(committed, sp.detailed_stats().reserved.current);
        // SAFETY: bin_from_size covers all 64 bytes and a is exclusively owned.
        unsafe {
            a.write_bytes(99, 64);
            heap.dealloc(a);
        }
        heap.collect(false);
        assert!(sp.os().stats().reset_bytes > 0);
        assert_eq!(sp.detailed_stats().committed.current, committed);
        let b = heap.alloc_zeroed(64);
        assert!(!b.is_null());
        // SAFETY: bin_from_size covers all 64 bytes and b is exclusively owned.
        unsafe {
            assert_eq!(core::slice::from_raw_parts(b, 64), &[0; 64]);
            heap.dealloc(b);
        }
        heap.collect(true);
        assert_eq!(sp.detailed_stats().committed.current, 0);
    }

    #[test]
    fn secure_extensions_permute_each_batch() {
        let sp = Subproc::new(MockMtOs::new());
        sp.set_secure(true);
        let mut heap = Theap::new(&sp);
        let blocks = core::array::from_fn::<_, 128, _>(|_| heap.alloc(64));
        for batch in blocks.as_chunks::<64>().0 {
            assert!(batch
                .windows(2)
                .any(|w| w[0].addr().abs_diff(w[1].addr()) != 64));
        }
        for (i, p) in blocks.into_iter().enumerate() {
            assert!(!p.is_null() && !blocks[..i].contains(&p));
            // SAFETY: the bin_from_size blocks above are live, distinct and owned by this heap.
            unsafe {
                heap.dealloc(p);
            }
        }
    }

    #[test]
    fn seeded_guarded_trials_replay_with_irregular_gaps() {
        let sp = Subproc::new(MockMtOs::new());
        sp.set_guarded_sample_rate(4);
        let draws = |seed| {
            sp.set_guarded_sample_seed(seed);
            core::array::from_fn::<_, 128, _>(|_| sp.should_sample_guarded())
        };
        let a = draws(77);
        assert_eq!(a, draws(77));
        assert_ne!(a, draws(78));
        assert!(a.windows(2).any(|w| w == [true, true]));
        assert!(a.windows(5).any(|w| w == [false; 5]));
    }

    #[test]
    fn detailed_stats_per_bin_and_report_formatting() {
        let subproc = Subproc::new(MockMtOs::new());
        let mut heap = Theap::new(&subproc);
        let p1 = heap.alloc(64);
        let p2 = heap.alloc(256);
        assert!(!p1.is_null());
        assert!(!p2.is_null());

        heap.flush_stats();
        let stats = subproc.detailed_stats();
        assert!(stats.pages.current >= 2);
        assert!(stats.arenas.current >= 1);
        assert!(stats.malloc_normal.total >= 320);

        let mut report = alloc::string::String::new();
        let _ = stats.format_report(&mut report);
        assert!(report.contains("heap stats:"));
        assert!(report.contains("reserved:"));
        assert!(report.contains("normal:"));

        // SAFETY: `p1` and `p2` are live allocations from `heap`.
        unsafe {
            assert_eq!(heap.try_dealloc(p1), Ok(()));
            assert_eq!(heap.try_dealloc(p2), Ok(()));
        }
    }

    #[test]
    fn heap_profiler_sampling_and_pprof_wire_export() {
        let subproc = Subproc::new(MockMtOs::new());
        subproc.set_profile_sample_period(128);
        let mut heap = Theap::new(&subproc);

        let p1 = heap.alloc(128);
        let p2 = heap.alloc(256);
        assert!(!p1.is_null());
        assert!(!p2.is_null());

        assert!(subproc.profiler().sample_count() >= 2);
        assert_eq!(subproc.profiler().dropped_samples(), 0);

        let mut buf = [0u8; 4096];
        let written = subproc
            .profiler()
            .export_pprof(&mut buf)
            .expect("pprof export");
        assert!(written > 32);
        // Field 6 (string_table), wire type 2 => tag byte `(6 << 3) | 2 = 0x32`
        assert_eq!(buf[0], 0x32);
        // Check that `alloc_objects` and `vzalloc_bin` appear in the encoded string_table.
        assert!(buf[..written].windows(13).any(|w| w == b"alloc_objects"));
        assert!(buf[..written].windows(11).any(|w| w == b"vzalloc_bin"));

        // SAFETY: `p1` and `p2` are live allocations from `heap`.
        unsafe {
            heap.dealloc(p1);
            heap.dealloc(p2);
        }
    }

    #[test]
    fn alignment_guaranteed_for_odd_word_sizes_with_align16() {
        let mut heap = Heap::new(MockOsMemory::new(4096));
        for size in [24usize, 40, 56] {
            let mut ptrs = Vec::new();
            for _ in 0..8 {
                let p = heap.alloc_aligned(size, 16);
                assert!(!p.is_null());
                assert_eq!(
                    p.addr() % 16,
                    0,
                    "Heap alloc_aligned({size}, 16) misaligned"
                );
                ptrs.push(p);
            }
            for p in ptrs {
                // SAFETY: `p` was allocated by `heap` and is live.
                unsafe { heap.dealloc(p) };
            }
        }

        let subproc = Subproc::new(MockMtOs::new());
        let mut theap = Theap::new(&subproc);
        for size in [24usize, 40, 56] {
            let expected_tight = if mi_core::TIGHT_SMALL_BINS {
                size
            } else {
                size + 8
            };
            for _ in 0..8 {
                let p8 = theap.alloc_aligned(size, 8);
                assert!(!p8.is_null());
                assert_eq!(p8.addr() % 8, 0);
                let page8 = subproc.lookup_page(p8.addr() as u64);
                assert!(!page8.is_null());
                // SAFETY: `page8` is a live page in `subproc`.
                assert_eq!(unsafe { (*page8).block_size }, expected_tight);
                // SAFETY: `p8` was allocated from `subproc` via `theap`.
                unsafe { theap.dealloc(p8) };

                let p16 = theap.alloc_aligned(size, 16);
                assert!(!p16.is_null());
                assert_eq!(
                    p16.addr() % 16,
                    0,
                    "Theap alloc_aligned({size}, 16) misaligned"
                );
                let page16 = subproc.lookup_page(p16.addr() as u64);
                assert!(!page16.is_null());
                // SAFETY: `page16` is a live page in `subproc`.
                assert!(unsafe { (*page16).block_size } >= size + 8);
                // SAFETY: `p16` was allocated from `subproc` via `theap`.
                unsafe { theap.dealloc(p16) };
            }
        }
    }

    #[test]
    fn secure_levels_0_to_4_hardening() {
        // Level 0: no freelist encoding, no guard page, no padding.
        {
            let subproc = Subproc::new(MockMtOs::new());
            subproc.set_secure_level(0);
            assert_eq!(subproc.secure_level(), 0);
            assert!(!subproc.is_secure());
            let mut heap = Theap::new(&subproc);
            let p = heap.alloc(64);
            assert!(!p.is_null());
            let page = subproc.lookup_page(p.addr() as u64);
            // SAFETY: `page` is a live page in `subproc`.
            unsafe {
                assert!(!(*page).is_secure);
                assert_eq!((*page).guard_size, 0);
                assert_eq!((*page).has_padding, cfg!(feature = "debug-full"));
                heap.dealloc(p);
            }
        }

        // Level 1: encoded freelists, no guard page, no padding.
        {
            let subproc = Subproc::new(MockMtOs::new());
            subproc.set_secure_level(1);
            assert_eq!(subproc.secure_level(), 1);
            assert!(subproc.is_secure());
            let mut heap = Theap::new(&subproc);
            let p = heap.alloc(64);
            assert!(!p.is_null());
            let page = subproc.lookup_page(p.addr() as u64);
            // SAFETY: `page` is a live page in `subproc`.
            unsafe {
                assert!((*page).is_secure);
                assert_eq!((*page).guard_size, 0);
                assert_eq!((*page).has_padding, cfg!(feature = "debug-full"));
                heap.dealloc(p);
            }
        }

        // Level 2: trailing OS guard page protected on alloc and restored on retire.
        {
            let subproc = Subproc::new(MockMtOs::new());
            subproc.set_secure_level(2);
            let mut heap = Theap::new(&subproc);
            let p = heap.alloc(64);
            assert!(!p.is_null());
            assert!(subproc.os().stats().protect_calls >= 1);
            let page = subproc.lookup_page(p.addr() as u64);
            // SAFETY: `page` is a live page in `subproc`.
            unsafe {
                assert!((*page).guard_size > 0);
                assert!(!(*page).guard_ptr.is_null());
                assert_eq!((*page).has_padding, cfg!(feature = "debug-full"));
                heap.dealloc(p);
            }
            let protect_before_retire = subproc.os().stats().protect_calls;
            heap.collect(true);
            assert!(subproc.os().stats().protect_calls > protect_before_retire);
        }

        // Level 3: padding canary overflow detection.
        {
            let subproc = Subproc::new(MockMtOs::new());
            subproc.set_secure_level(3);
            let mut heap = Theap::new(&subproc);
            assert!(!heap.has_direct_page(64));
            let p = heap.alloc(64);
            assert!(!p.is_null());
            let page = subproc.lookup_page(p.addr() as u64);
            // SAFETY: `page` is a live page with padding enabled; writing 1 byte past `usable`
            // corrupts the canary.
            unsafe {
                assert!((*page).has_padding);
                let usable = Page::usable_block_size_raw(page);
                assert!(usable >= 64);
                assert!(usable < (*page).block_size);
                p.add(usable).write(0xAA);
                assert_eq!(heap.try_dealloc(p), Err(SecurityError::CorruptedCanary));
            }
        }

        // Level 4: double-free detection even in `dealloc`, plus `try_dealloc`.
        {
            let subproc = Subproc::new(MockMtOs::new());
            subproc.set_secure_level(4);
            let mut heap = Theap::new(&subproc);
            let p = heap.alloc(64);
            assert!(!p.is_null());
            // SAFETY: `p` is a live block; second `dealloc` must be ignored safely.
            unsafe {
                heap.dealloc(p);
                heap.dealloc(p);
                assert_eq!(heap.try_dealloc(p), Err(SecurityError::DoubleFree));
            }
        }
    }

    #[cfg(feature = "debug-full")]
    #[test]
    fn debug_full_uninit_and_freed_fill() {
        let subproc = Subproc::new(MockMtOs::new());
        let mut heap = Theap::new(&subproc);
        let p = heap.alloc(64);
        assert!(!p.is_null());
        let page = subproc.lookup_page(p.addr() as u64);
        // SAFETY: `p` is a live block with `usable` bytes filled with `DEBUG_UNINIT_BYTE`.
        unsafe {
            let usable = Page::usable_block_size_raw(page);
            assert_eq!(
                core::slice::from_raw_parts(p, usable),
                alloc::vec![mi_core::DEBUG_UNINIT_BYTE; usable]
            );
            p.write_bytes(0x11, usable);
            heap.dealloc(p);
            assert_eq!(
                core::slice::from_raw_parts(
                    p.add(core::mem::size_of::<usize>()),
                    usable - core::mem::size_of::<usize>()
                ),
                alloc::vec![mi_core::DEBUG_FREED_BYTE; usable - core::mem::size_of::<usize>()]
            );
        }
    }

    #[test]
    fn theap_check_owned_distinguishes_heaps_and_foreign_ptrs() {
        let subproc = Subproc::new(MockMtOs::new());
        let mut h1 = Theap::new(&subproc);
        let mut h2 = Theap::new(&subproc);

        let p1 = h1.alloc(64);
        let p2 = h2.alloc(64);
        assert!(!p1.is_null() && !p2.is_null());

        let stack_var = 42u64;
        assert!(!h1.check_owned(core::ptr::null()));
        assert!(!h1.check_owned((&raw const stack_var).cast()));
        assert!(h1.check_owned(p1));
        assert!(!h1.check_owned(p2));
        assert!(h2.check_owned(p2));
        assert!(!h2.check_owned(p1));

        // SAFETY: `p1` and `p2` are live blocks owned by `h1` and `h2` respectively.
        unsafe {
            h1.dealloc(p1);
            h2.dealloc(p2);
        }
    }

    #[test]
    fn options_catalog_size_and_report() {
        assert_eq!(options::OPTION_COUNT, 42);
        assert_eq!(option_default(MiOption::ArenaReserve), 1024 * 1024);
        assert_eq!(option_default(MiOption::GenericCollect), 10_000);
        assert_eq!(option_default(MiOption::AllowThp), 1);
        assert_eq!(option_name(MiOption::GuardedPrecise), "guarded_precise");
        assert_eq!(
            option_env_name(MiOption::DisallowOsAlloc),
            "MIMALLOC_DISALLOW_OS_ALLOC"
        );
        assert_eq!(
            option_get_size(MiOption::ArenaReserve),
            1024 * 1024 * 1024
        );

        let mut report = alloc::string::String::new();
        format_options_report(&mut report).unwrap();
        assert!(report.contains("option show_errors:"));
        assert!(report.contains("option generic_collect:"));
        assert!(report.contains("option allow_thp:"));
    }

    #[test]
    fn guarded_min_max_and_precise_options() {
        let subproc = Subproc::new(MockMtOs::new());
        subproc.set_guarded_sample_rate(1);
        subproc.set_guarded_min(64);
        subproc.set_guarded_max(256);
        subproc.set_guarded_precise(true);

        assert!(!subproc.should_sample_guarded_for_size(32));
        assert!(subproc.should_sample_guarded_for_size(128));
        assert!(!subproc.should_sample_guarded_for_size(512));

        let mut heap = Theap::new(&subproc);
        let p = heap.alloc(100);
        assert!(!p.is_null());
        let page = subproc.lookup_page(p.addr() as u64);
        // SAFETY: `page` is a live guarded page in `subproc`.
        unsafe {
            assert!((*page).is_guarded);
            let guard_addr = (*page).guard_ptr.addr();
            assert_eq!(guard_addr - p.addr(), 100);
            heap.dealloc(p);
        }
    }

    #[test]
    fn disallow_os_alloc_and_generic_collect_options() {
        {
            let subproc = Subproc::new(MockMtOs::new());
            subproc.set_disallow_os_alloc(true);
            let mut heap = Theap::new(&subproc);
            assert!(heap.alloc(64).is_null());
            assert!(heap.alloc(1024 * 1024).is_null());
        }

        {
            let subproc = Subproc::new(MockMtOs::new());
            subproc.set_generic_collect_period(3);
            let mut heap = Theap::new(&subproc);
            let p1 = heap.alloc(64);
            let p2 = heap.alloc(64);
            assert!(!p1.is_null() && !p2.is_null());
            // SAFETY: `p1` and `p2` are live blocks owned by `heap`.
            unsafe {
                heap.dealloc(p1);
                heap.dealloc(p2);
            }
            // Trigger 3 generic allocations (alloc(128) hits empty direct page -> alloc_generic).
            let p3 = heap.alloc(128);
            let p4 = heap.alloc(256);
            let p5 = heap.alloc(512);
            assert!(!p3.is_null() && !p4.is_null() && !p5.is_null());
            // SAFETY: `p3`, `p4`, `p5` are live blocks owned by `heap`.
            unsafe {
                heap.dealloc(p3);
                heap.dealloc(p4);
                heap.dealloc(p5);
            }
        }
    }

    #[test]
    fn max_errors_rate_limiting() {
        let prev = option_get(MiOption::MaxErrors);
        options::reset_diagnostic_counts();
        option_set(MiOption::MaxErrors, 2);
        assert!(try_consume_error_slot());
        assert!(try_consume_error_slot());
        assert!(!try_consume_error_slot());
        options::reset_diagnostic_counts();
        option_set(MiOption::MaxErrors, prev);
    }

    #[test]
    fn options_purge_disabled_threadpool_collect_reduce_and_os_primitives() {
        let os = MockMtOs::new();
        let subproc = Subproc::new(os);
        option_set(MiOption::PurgeDelay, -1);
        option_set(MiOption::ArenaPurgeMult, 5);
        option_set(MiOption::MaxSegmentReclaim, 0);
        apply_options_to_subproc(&subproc);

        assert!(subproc.purge_disabled());
        let mut heap = Theap::new(&subproc);
        heap.set_in_threadpool(true);
        assert!(heap.is_in_threadpool());

        let p = heap.alloc(65_536);
        assert!(!p.is_null());
        // SAFETY: `p` is a live block allocated from `heap`.
        unsafe { heap.dealloc(p) };
        // Non-forced collect must NOT purge while `PurgeDelay == -1`.
        assert_eq!(heap.collect(false), 0);
        // `collect_reduce(0)` forces purge even when `PurgeDelay == -1`.
        assert!(heap.collect_reduce(0) > 0);

        // `MaxSegmentReclaim == 0` disables reclaiming abandoned pages.
        let page = subproc.alloc_fresh_page(mi_core::bin_from_size(64), 64, 1).unwrap();
        // SAFETY: `page` is an empty detached Active page.
        unsafe { subproc.abandon_page(page) };
        assert!(subproc.try_reclaim_page(mi_core::bin_from_size(64), 2).is_none());

        // Restore default option values so subsequent tests are unaffected.
        option_set(MiOption::PurgeDelay, option_default(MiOption::PurgeDelay));
        option_set(
            MiOption::ArenaPurgeMult,
            option_default(MiOption::ArenaPurgeMult),
        );
        option_set(
            MiOption::MaxSegmentReclaim,
            option_default(MiOption::MaxSegmentReclaim),
        );

        #[cfg(not(miri))]
        {
            let native = mi_sys::NativeOsMemory::new();
            assert!(native.numa_node_count() >= 1);
            assert!(native.current_numa_node() >= 0);
            native.set_allow_thp(true);
            native.set_os_tag(100);
            native.set_retry_on_oom_ms(400);
        }
    }

    #[test]
    fn miri_unified_external_arena_aligned_at_and_visit() {
        let os = MockMtOs::new();
        let shared_raw: *mut PageMap = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(PageMap::new()));
        // SAFETY: `shared_raw` remains live until reclaimed below after `sub` drops.
        let sub = Subproc::new_with_shared_page_map(os, unsafe { &*shared_raw });

        // 1. Register a 128 KiB slice-aligned external arena and allocate via Theap::new_ex.
        // SAFETY: `info.ptr` is 64 KiB-aligned and valid for 128 KiB until released below.
        let ext_info = unsafe {
            sub.os()
                .alloc_aligned(2 * mi_core::ARENA_SLICE_SIZE, mi_core::ARENA_SLICE_SIZE)
        }
        .unwrap();
        // SAFETY: `ext_info.ptr` is exclusively owned until `sub` drops and `os.free` runs.
        let arena_id = unsafe {
            sub.register_external_arena(ext_info.ptr, ext_info.size, true, true, true)
        }
        .expect("external arena id");
        {
            let mut heap = Theap::new_ex(&sub, 7, true, arena_id);
            let p1 = heap.alloc(128);
            let p2 = heap.alloc(128);
            assert!(!p1.is_null() && !p2.is_null());
            assert!(heap.check_owned(p1));
            assert!(heap.check_owned(p2));
            let mut areas = 0usize;
            let mut blocks = 0usize;
            assert!(heap.visit_blocks_ex(true, |area, blk| {
                assert_eq!(area.heap_tag, 7);
                if blk.is_null() {
                    areas += 1;
                } else {
                    blocks += 1;
                }
                true
            }));
            assert_eq!(areas, 1);
            assert_eq!(blocks, 2);
            // SAFETY: `heap` and its blocks are exclusively owned for destruction.
            unsafe { heap.destroy() };
        }

        // 2. Normal-bin `alloc_aligned_at` with non-multiple offset + `Page::block_start_raw`.
        {
            let mut heap = Theap::new(&sub);
            let p = heap.alloc_aligned_at(48, 64, 8);
            assert!(!p.is_null());
            assert_eq!((p.addr() + 8) % 64, 0);
            assert!(heap.check_owned(p));
            // SAFETY: `p` is a live block allocated by `heap`.
            unsafe {
                p.write_bytes(0x5A, 48);
                heap.dealloc(p);
            }
            heap.delete();
        }

        // 3. Abandoned visit on shared PageMap `Subproc`.
        {
            let mut heap = Theap::new_ex(&sub, 19, false, 0);
            let p = heap.alloc(64);
            assert!(!p.is_null());
            heap.delete();
            let mut ab_blocks = 0usize;
            // SAFETY: `sub` has no concurrent mutations during this visit.
            assert!(unsafe {
                sub.visit_abandoned_blocks(19, true, |area, blk| {
                    assert_eq!(area.heap_tag, 19);
                    if !blk.is_null() {
                        ab_blocks += 1;
                    }
                    true
                })
            });
            assert!(ab_blocks >= 1);
            let mut cleaner = Theap::new(&sub);
            // SAFETY: `p` is a live block from `sub`.
            unsafe { cleaner.dealloc(p) };
            cleaner.collect(true);
        }

        drop(sub);
        // SAFETY: `shared_raw` was allocated via `Box::into_raw` exclusively for `sub` and `sub` is dropped.
        unsafe {
            let mut boxed = alloc::boxed::Box::from_raw(shared_raw);
            boxed.release_all(&MockMtOs::new());
        }
        // SAFETY: `ext_info` was donated exclusively and `sub` has been dropped.
        unsafe {
            MockMtOs::new().free(ext_info.ptr, ext_info.size, mi_core::ARENA_SLICE_SIZE);
        }
    }
}
