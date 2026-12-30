//! Deterministic in-heap mock OS primitive backend for Miri and unit tests.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::{validate_alloc_params, OsAllocInfo, OsError, OsMemory, OsProtect};

/// Snapshot of [`MockOsMemory`] accounting counters.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MockOsStats {
    pub reserved_bytes: usize,
    pub committed_bytes: usize,
    pub decommitted_bytes: usize,
    pub reset_bytes: usize,
    pub protect_calls: usize,
    pub active_regions: usize,
}

/// Simulated [`OsMemory`] backed by `alloc::alloc` so Miri can verify provenance and bounds.
#[derive(Debug)]
pub struct MockOsMemory {
    page_size: usize,
    reserved_bytes: AtomicUsize,
    committed_bytes: AtomicUsize,
    decommitted_bytes: AtomicUsize,
    reset_bytes: AtomicUsize,
    protect_calls: AtomicUsize,
    active_regions: AtomicUsize,
    clock_ms: AtomicU64,
    rng_state: AtomicU64,
    thread_id: AtomicUsize,
}

impl MockOsMemory {
    /// Creates a new mock backend with the given simulated `page_size`.
    #[must_use]
    pub const fn new(page_size: usize) -> Self {
        let effective = if page_size == 0 || !page_size.is_power_of_two() {
            4096
        } else {
            page_size
        };
        Self {
            page_size: effective,
            reserved_bytes: AtomicUsize::new(0),
            committed_bytes: AtomicUsize::new(0),
            decommitted_bytes: AtomicUsize::new(0),
            reset_bytes: AtomicUsize::new(0),
            protect_calls: AtomicUsize::new(0),
            active_regions: AtomicUsize::new(0),
            clock_ms: AtomicU64::new(1_000),
            rng_state: AtomicU64::new(0x9E37_79B9_7F4A_7C15),
            thread_id: AtomicUsize::new(1),
        }
    }

    /// Advances the simulated monotonic clock by `delta_ms`.
    pub fn advance_clock_ms(&self, delta_ms: u64) {
        self.clock_ms.fetch_add(delta_ms, Ordering::Relaxed);
    }

    /// Sets the simulated current thread ID for deterministic tests.
    pub fn set_thread_id(&self, tid: usize) {
        self.thread_id.store(tid, Ordering::Relaxed);
    }

    /// Returns a point-in-time snapshot of simulated memory accounting.
    #[must_use]
    pub fn stats(&self) -> MockOsStats {
        MockOsStats {
            reserved_bytes: self.reserved_bytes.load(Ordering::Relaxed),
            committed_bytes: self.committed_bytes.load(Ordering::Relaxed),
            decommitted_bytes: self.decommitted_bytes.load(Ordering::Relaxed),
            reset_bytes: self.reset_bytes.load(Ordering::Relaxed),
            protect_calls: self.protect_calls.load(Ordering::Relaxed),
            active_regions: self.active_regions.load(Ordering::Relaxed),
        }
    }
}

impl OsMemory for MockOsMemory {
    fn page_size(&self) -> usize {
        self.page_size
    }

    unsafe fn reserve_aligned(
        &self,
        size: usize,
        align: usize,
        commit: bool,
    ) -> Result<OsAllocInfo, OsError> {
        let (aligned_size, aligned_align) = validate_alloc_params(size, align, self.page_size)?;
        let layout = Layout::from_size_align(aligned_size, aligned_align)
            .map_err(|_| OsError::InvalidSize)?;
        // SAFETY: `layout.size() > 0` and `layout.align()` is a valid power of two.
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).ok_or(OsError::OutOfMemory)?;
        self.reserved_bytes.fetch_add(aligned_size, Ordering::Relaxed);
        if commit {
            self.committed_bytes.fetch_add(aligned_size, Ordering::Relaxed);
        }
        self.active_regions.fetch_add(1, Ordering::Relaxed);
        Ok(OsAllocInfo {
            ptr,
            size: aligned_size,
            is_committed: commit,
            is_zero: true,
            is_large: false,
        })
    }

    unsafe fn reserve_huge_os_pages(
        &self,
        size: usize,
        _numa_node: i32,
    ) -> Result<OsAllocInfo, OsError> {
        // SAFETY: Caller upholds `reserve_aligned` contract with `commit = true`.
        let mut info = unsafe { self.reserve_aligned(size, self.page_size, true) }?;
        info.is_large = true;
        Ok(info)
    }

    unsafe fn free(&self, ptr: NonNull<u8>, size: usize, align: usize) {
        let Ok((aligned_size, aligned_align)) =
            validate_alloc_params(size, align, self.page_size)
        else {
            return;
        };
        let Ok(layout) = Layout::from_size_align(aligned_size, aligned_align) else {
            return;
        };
        // SAFETY: Caller guarantees `ptr` was allocated with `layout` via `alloc_zeroed`.
        unsafe { dealloc(ptr.as_ptr(), layout) };
        self.reserved_bytes.fetch_sub(aligned_size, Ordering::Relaxed);
        let prev_committed = self.committed_bytes.load(Ordering::Relaxed);
        let sub = prev_committed.min(aligned_size);
        self.committed_bytes.fetch_sub(sub, Ordering::Relaxed);
        self.active_regions.fetch_sub(1, Ordering::Relaxed);
    }

    unsafe fn decommit(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a live writable allocation.
        unsafe {
            ptr.as_ptr().write_bytes(0, size);
        }
        self.decommitted_bytes.fetch_add(size, Ordering::Relaxed);
        let prev_committed = self.committed_bytes.load(Ordering::Relaxed);
        self.committed_bytes
            .fetch_sub(prev_committed.min(size), Ordering::Relaxed);
        Ok(())
    }

    unsafe fn recommit(&self, _ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        self.committed_bytes.fetch_add(size, Ordering::Relaxed);
        Ok(())
    }

    unsafe fn reset(&self, _ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        self.reset_bytes.fetch_add(size, Ordering::Relaxed);
        Ok(())
    }

    unsafe fn protect(
        &self,
        _ptr: NonNull<u8>,
        _size: usize,
        _prot: OsProtect,
    ) -> Result<(), OsError> {
        self.protect_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn clock_now_ms(&self) -> u64 {
        self.clock_ms.load(Ordering::Relaxed)
    }

    fn fill_random(&self, buf: &mut [u8]) -> Result<(), OsError> {
        let mut s = self.rng_state.load(Ordering::Relaxed);
        for chunk in buf.chunks_mut(8) {
            s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let bytes = z.to_le_bytes();
            for (dst, &src) in chunk.iter_mut().zip(bytes.iter()) {
                *dst = src;
            }
        }
        self.rng_state.store(s, Ordering::Relaxed);
        Ok(())
    }

    fn current_thread_id(&self) -> usize {
        self.thread_id.load(Ordering::Relaxed)
    }
}
