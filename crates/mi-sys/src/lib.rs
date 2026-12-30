//! Minimal OS virtual memory, clock, entropy, and thread-ID layer (Fase 2, `mimalloc` v3.7.3).
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(any(test, feature = "mock"))]
extern crate alloc;

use core::ptr::NonNull;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::WindowsOsMemory;
#[cfg(windows)]
pub type NativeOsMemory = WindowsOsMemory;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::UnixOsMemory;
#[cfg(unix)]
pub type NativeOsMemory = UnixOsMemory;

#[cfg(any(test, feature = "mock"))]
pub mod mock;
#[cfg(any(test, feature = "mock"))]
pub use mock::{MockOsMemory, MockOsStats};

/// Protection level for virtual memory pages (`VirtualProtect` / `mprotect`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OsProtect {
    NoAccess,
    ReadWrite,
}

/// Metadata returned by [`OsMemory::reserve_aligned`] / [`OsMemory::alloc_aligned`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OsAllocInfo {
    pub ptr: NonNull<u8>,
    pub size: usize,
    pub is_committed: bool,
    pub is_zero: bool,
    pub is_large: bool,
}

/// Errors returned by OS virtual memory and entropy primitives.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OsError {
    InvalidSize,
    InvalidAlign,
    OutOfMemory,
    OsFailure,
}

/// Minimal OS primitive backend (`src/prim/os.c` + `prim.c` equivalent).
pub trait OsMemory {
    /// Returns the OS page size in bytes (always a non-zero power of two).
    fn page_size(&self) -> usize;

    /// Reserves `size` bytes aligned to `align`, optionally committing physical backing (`commit`).
    ///
    /// # Safety
    /// Caller must eventually pair a successful allocation with [`OsMemory::free`]
    /// using a compatible `(ptr, size, align)` tuple and must not access uncommitted or freed memory.
    unsafe fn reserve_aligned(
        &self,
        size: usize,
        align: usize,
        commit: bool,
    ) -> Result<OsAllocInfo, OsError>;

    /// Reserves and commits `size` zeroed bytes aligned to `align`.
    ///
    /// # Safety
    /// Same safety requirements as [`OsMemory::reserve_aligned`].
    unsafe fn alloc_aligned(&self, size: usize, align: usize) -> Result<OsAllocInfo, OsError> {
        // SAFETY: Caller upholds `reserve_aligned` contract with `commit = true`.
        unsafe { self.reserve_aligned(size, align, true) }
    }

    /// Reserves and commits `size` bytes backed by OS large/huge pages (`MAP_HUGETLB` on Linux,
    /// `MEM_LARGE_PAGES` on Windows).
    ///
    /// # Safety
    /// Same safety contract as [`OsMemory::reserve_aligned`].
    unsafe fn reserve_huge_os_pages(
        &self,
        size: usize,
        numa_node: i32,
    ) -> Result<OsAllocInfo, OsError> {
        let _ = (size, numa_node);
        Err(OsError::OutOfMemory)
    }

    /// Releases a virtual memory region previously allocated with [`OsMemory::reserve_aligned`].
    ///
    /// # Safety
    /// `ptr`, `size`, and `align` must correspond to a live region from [`OsMemory::reserve_aligned`].
    unsafe fn free(&self, ptr: NonNull<u8>, size: usize, align: usize);

    /// Decommits physical pages backing `[ptr, ptr + size)` while keeping address space reserved.
    ///
    /// # Safety
    /// `[ptr, ptr + size)` must be a valid page-aligned subrange of a live allocation.
    unsafe fn decommit(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError>;

    /// Recommits previously reserved or decommitted pages in `[ptr, ptr + size)`.
    ///
    /// # Safety
    /// `[ptr, ptr + size)` must be a valid page-aligned subrange of a live reserved allocation.
    unsafe fn recommit(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError>;

    /// Advises the OS that pages in `[ptr, ptr + size)` may be discarded lazily.
    ///
    /// # Safety
    /// `[ptr, ptr + size)` must be a valid page-aligned subrange of a live allocation.
    unsafe fn reset(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError>;

    /// Changes page protection (`NoAccess` / `ReadWrite`) for guard pages (`sample-guarded` / `secure`).
    ///
    /// # Safety
    /// `[ptr, ptr + size)` must be a valid page-aligned subrange of a live committed allocation.
    unsafe fn protect(&self, ptr: NonNull<u8>, size: usize, prot: OsProtect) -> Result<(), OsError>;

    /// Returns a monotonic timestamp in milliseconds (`_mi_prim_clock_now`).
    fn clock_now_ms(&self) -> u64;

    /// Fills `buf` with OS cryptographic random bytes (`_mi_prim_random_buf`).
    fn fill_random(&self, buf: &mut [u8]) -> Result<(), OsError>;

    /// Returns an identifier for the calling thread (`_mi_prim_thread_id`).
    fn current_thread_id(&self) -> usize;

    /// Returns the number of NUMA nodes available on the host (at least `1`).
    fn numa_node_count(&self) -> usize {
        1
    }

    /// Returns the NUMA node index of the calling thread (`0` if unavailable).
    fn current_numa_node(&self) -> i32 {
        0
    }

    /// Enables or disables Transparent Huge Pages (THP) for future allocations.
    fn set_allow_thp(&self, _allow: bool) {}

    /// Sets the OS memory-tagging identifier (used on macOS/iOS `VM_MAKE_TAG`).
    fn set_os_tag(&self, _tag: i32) {}

    /// Sets the OOM retry budget in milliseconds (`MiOption::RetryOnOom`).
    fn set_retry_on_oom_ms(&self, _ms: u64) {}

    /// Binds `[ptr, ptr + size)` to `numa_node` (`>= 0`) on a best-effort basis.
    ///
    /// # Safety
    /// `[ptr, ptr + size)` must be a valid live virtual memory region.
    unsafe fn bind_numa_node(&self, _ptr: NonNull<u8>, _size: usize, _numa_node: i32) {}
}

/// Validates and rounds `(size, align)` against `page_size` using `mi_core::align_up`.
pub(crate) fn validate_alloc_params(
    size: usize,
    align: usize,
    page_size: usize,
) -> Result<(usize, usize), OsError> {
    if size == 0 {
        return Err(OsError::InvalidSize);
    }
    if align == 0 || !align.is_power_of_two() {
        return Err(OsError::InvalidAlign);
    }
    let effective_page = if page_size == 0 || !page_size.is_power_of_two() {
        4096
    } else {
        page_size
    };
    let aligned_align = align.max(effective_page);
    let aligned_size = mi_core::align_up(size, effective_page).ok_or(OsError::InvalidSize)?;
    Ok((aligned_size, aligned_align))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_backend_reserve_commit_protect_clock_and_random() {
        let os = MockOsMemory::new(4096);
        assert_eq!(os.page_size(), 4096);

        // SAFETY: invalid parameters fail before any allocation occurs.
        assert_eq!(
            unsafe { os.alloc_aligned(0, 4096) },
            Err(OsError::InvalidSize)
        );
        // SAFETY: invalid parameters fail before any allocation occurs.
        assert_eq!(
            unsafe { os.alloc_aligned(4096, 3) },
            Err(OsError::InvalidAlign)
        );

        let size = 65_536;
        let align = 65_536;
        // Reserve without committing first, then recommit.
        // SAFETY: valid size/align; freed below.
        let info = unsafe { os.reserve_aligned(size, align, false) }.expect("mock reserve");
        assert!(!info.is_committed);
        assert_eq!(info.ptr.as_ptr().addr() % align, 0);
        assert_eq!(os.stats().reserved_bytes, size);
        assert_eq!(os.stats().committed_bytes, 0);

        // SAFETY: `[info.ptr, info.ptr + size)` is a live reserved region.
        unsafe { os.recommit(info.ptr, size) }.expect("mock recommit");
        assert_eq!(os.stats().committed_bytes, size);

        // SAFETY: `[info.ptr, info.ptr + 4096)` is a valid subrange.
        unsafe { os.protect(info.ptr, 4096, OsProtect::NoAccess) }.expect("protect noaccess");
        // SAFETY: `[info.ptr, info.ptr + 4096)` is a valid subrange.
        unsafe { os.protect(info.ptr, 4096, OsProtect::ReadWrite) }.expect("protect rw");
        assert_eq!(os.stats().protect_calls, 2);

        // SAFETY: `[info.ptr, info.ptr + size)` is live.
        unsafe { os.reset(info.ptr, size) }.expect("mock reset");
        // SAFETY: `[info.ptr, info.ptr + size)` is live.
        unsafe { os.decommit(info.ptr, size) }.expect("mock decommit");
        assert_eq!(os.stats().committed_bytes, 0);

        // SAFETY: `info.ptr` was allocated with `(size, align)` from `os`.
        unsafe { os.free(info.ptr, size, align) };
        let stats_end = os.stats();
        assert_eq!(stats_end.active_regions, 0);
        assert_eq!(stats_end.reserved_bytes, 0);

        // Clock, random, and thread ID.
        let t0 = os.clock_now_ms();
        os.advance_clock_ms(15);
        assert_eq!(os.clock_now_ms(), t0 + 15);
        let mut rng_buf = [0u8; 32];
        os.fill_random(&mut rng_buf).expect("mock rng");
        assert!(rng_buf.iter().any(|&b| b != 0));
        os.set_thread_id(42);
        assert_eq!(os.current_thread_id(), 42);
    }

    #[test]
    fn native_backend_reserve_commit_protect_clock_rng_and_overaligned() {
        let os = NativeOsMemory::new();
        let page = os.page_size();
        assert!(page >= 4096 && page.is_power_of_two());
        assert_ne!(os.current_thread_id(), 0);

        let t0 = os.clock_now_ms();
        let mut rng = [0u8; 32];
        os.fill_random(&mut rng).expect("native rng");
        assert!(rng.iter().any(|&b| b != 0));

        // 1. Reserve-only -> recommit -> protect -> reset -> decommit -> free.
        let size = 65_536;
        // SAFETY: valid size/align; freed below.
        let info = unsafe { os.reserve_aligned(size, page, false) }.expect("native reserve");
        assert!(!info.is_committed);
        assert_eq!(info.ptr.as_ptr().addr() % page, 0);

        // SAFETY: `[info.ptr, info.ptr + size)` is a live reserved region.
        unsafe { os.recommit(info.ptr, size) }.expect("native recommit");
        // SAFETY: `info.ptr` is now committed and zeroed by OS.
        unsafe {
            let slice = core::slice::from_raw_parts_mut(info.ptr.as_ptr(), size);
            assert_eq!(slice[0], 0);
            slice[0] = 0x42;
            assert_eq!(slice[0], 0x42);
        }

        // Guard page toggle on first page.
        // SAFETY: `[info.ptr, info.ptr + page)` is committed.
        unsafe { os.protect(info.ptr, page, OsProtect::NoAccess) }.expect("protect noaccess");
        // SAFETY: `[info.ptr, info.ptr + page)` is live.
        unsafe { os.protect(info.ptr, page, OsProtect::ReadWrite) }.expect("protect rw");

        // SAFETY: `[info.ptr, info.ptr + size)` is live.
        unsafe { os.reset(info.ptr, size) }.expect("native reset");
        // SAFETY: `[info.ptr, info.ptr + size)` is live.
        unsafe { os.decommit(info.ptr, size) }.expect("native decommit");
        // SAFETY: `info.ptr` was allocated with `(size, page)` from `os`.
        unsafe { os.free(info.ptr, size, page) };

        // 2. Over-aligned 2 MiB region (exercises VirtualAlloc2 on Win10+ or probe fallback).
        let big_align = 2 * 1024 * 1024;
        let big_size = 2 * 1024 * 1024;
        // SAFETY: valid powers of two; freed below.
        let big = unsafe { os.alloc_aligned(big_size, big_align) }.expect("over-aligned alloc");
        assert!(big.is_committed);
        assert_eq!(big.ptr.as_ptr().addr() % big_align, 0);
        // SAFETY: `big.ptr` points to `big_size` committed bytes.
        unsafe {
            big.ptr.as_ptr().write_volatile(0x7F);
            assert_eq!(big.ptr.as_ptr().read_volatile(), 0x7F);
        }
        // SAFETY: `big.ptr` was allocated with `(big_size, big_align)` from `os`.
        unsafe { os.free(big.ptr, big_size, big_align) };

        let t1 = os.clock_now_ms();
        assert!(t1 >= t0);
    }
}
