//! Unix OS primitives (`mmap` / `munmap` / `madvise` / `mprotect` / `clock_gettime` / `getrandom`),
//! matching Microsoft `mimalloc` `src/prim/unix/prim.c`.

use core::ffi::{c_int, c_long, c_void};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crate::{validate_alloc_params, OsAllocInfo, OsError, OsMemory, OsProtect};

static ALLOW_THP: AtomicBool = AtomicBool::new(true);
static OS_TAG: AtomicI32 = AtomicI32::new(100);

const PROT_NONE: c_int = 0;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_PRIVATE: c_int = 0x02;
const MAP_ANONYMOUS: c_int = if cfg!(any(target_os = "macos", target_os = "ios", target_os = "freebsd")) {
    0x1000
} else {
    0x20
};
const MAP_NORESERVE: c_int = if cfg!(any(target_os = "macos", target_os = "ios", target_os = "freebsd")) {
    0x0040
} else {
    0x4000
};
const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

const MADV_DONTNEED: c_int = 4;
const MADV_FREE: c_int = if cfg!(any(target_os = "macos", target_os = "ios", target_os = "freebsd")) {
    5
} else {
    8
};
#[cfg(any(target_os = "linux", target_os = "android"))]
const MADV_HUGEPAGE: c_int = 14;
#[cfg(any(target_os = "linux", target_os = "android"))]
const MADV_NOHUGEPAGE: c_int = 15;
#[cfg(any(target_os = "linux", target_os = "android"))]
const PR_SET_THP_DISABLE: c_int = 41;
#[cfg(any(target_os = "linux", target_os = "android"))]
const MAP_HUGETLB: c_int = 0x40000;
#[cfg(any(target_os = "linux", target_os = "android"))]
const MAP_HUGE_2MB: c_int = 21 << 26;
#[cfg(any(target_os = "linux", target_os = "android"))]
const MAP_HUGE_1GB: c_int = 30 << 26;

const SC_PAGESIZE: c_int = if cfg!(any(target_os = "macos", target_os = "ios")) {
    29
} else {
    30
};

const CLOCK_MONOTONIC: c_int = if cfg!(any(target_os = "macos", target_os = "ios")) {
    6
} else if cfg!(target_os = "freebsd") {
    4
} else {
    1
};

#[repr(C)]
struct Timespec {
    tv_sec: c_long,
    tv_nsec: c_long,
}

extern "C" {
    fn sysconf(name: c_int) -> c_long;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: isize,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn madvise(addr: *mut c_void, len: usize, advice: c_int) -> c_int;
    fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
    fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
    fn pthread_self() -> usize;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn getrandom(buf: *mut c_void, buflen: usize, flags: u32) -> isize;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn prctl(option: c_int, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> c_int;
    #[cfg(target_os = "linux")]
    fn syscall(num: c_long, ...) -> c_long;
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
    fn arc4random_buf(buf: *mut c_void, nbytes: usize);
}

#[inline]
fn mmap_fd_tag() -> c_int {
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        let tag = OS_TAG.load(Ordering::Relaxed);
        if (1..=255).contains(&tag) {
            return tag << 24;
        }
    }
    -1
}

/// Unix OS primitive backend using direct POSIX syscalls (zero external crates).
#[derive(Copy, Clone, Debug, Default)]
pub struct UnixOsMemory;

impl UnixOsMemory {
    /// Creates a new [`UnixOsMemory`] handle.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl OsMemory for UnixOsMemory {
    fn page_size(&self) -> usize {
        // SAFETY: `sysconf(_SC_PAGESIZE)` is a thread-safe query returning page size or `-1`.
        let raw = unsafe { sysconf(SC_PAGESIZE) };
        if raw <= 0 {
            4096
        } else {
            let p = raw as usize;
            if p.is_power_of_two() { p } else { 4096 }
        }
    }

    unsafe fn reserve_aligned(
        &self,
        size: usize,
        align: usize,
        commit: bool,
    ) -> Result<OsAllocInfo, OsError> {
        let page = self.page_size();
        let (aligned_size, aligned_align) = validate_alloc_params(size, align, page)?;
        let prot = if commit {
            PROT_READ | PROT_WRITE
        } else {
            PROT_NONE
        };
        let flags = if commit {
            MAP_PRIVATE | MAP_ANONYMOUS
        } else {
            MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE
        };

        if aligned_align <= page {
            // SAFETY: `mmap` with `MAP_PRIVATE | MAP_ANONYMOUS` and `fd = mmap_fd_tag()` asks the kernel
            // for a fresh page-aligned mapping of `aligned_size` bytes.
            let raw = unsafe { mmap(ptr::null_mut(), aligned_size, prot, flags, mmap_fd_tag(), 0) };
            if raw == MAP_FAILED {
                return Err(OsError::OutOfMemory);
            }
            let ptr = NonNull::new(raw.cast::<u8>()).ok_or(OsError::OutOfMemory)?;
            #[cfg(any(target_os = "linux", target_os = "android"))]
            if commit && aligned_size >= 2 * 1024 * 1024 {
                let advice = if ALLOW_THP.load(Ordering::Relaxed) {
                    MADV_HUGEPAGE
                } else {
                    MADV_NOHUGEPAGE
                };
                // SAFETY: `ptr` is a live `aligned_size`-byte anonymous mapping; THP hint is best-effort.
                unsafe {
                    let _ = madvise(ptr.as_ptr().cast(), aligned_size, advice);
                }
            }
            return Ok(OsAllocInfo {
                ptr,
                size: aligned_size,
                is_committed: commit,
                is_zero: true,
                is_large: false,
            });
        }

        let over_size = aligned_size
            .checked_add(aligned_align)
            .ok_or(OsError::InvalidSize)?;
        // SAFETY: Reserving `aligned_size + aligned_align` anonymous pages to trim to `aligned_align`.
        let raw = unsafe { mmap(ptr::null_mut(), over_size, prot, flags, mmap_fd_tag(), 0) };
        if raw == MAP_FAILED {
            return Err(OsError::OutOfMemory);
        }

        let base_addr = raw.addr();
        let Some(aligned_addr) = mi_core::align_up(base_addr, aligned_align) else {
            // SAFETY: `raw` is the live mapping of `over_size` bytes just returned by `mmap`.
            unsafe {
                let _ = munmap(raw, over_size);
            }
            return Err(OsError::InvalidSize);
        };

        let prefix = aligned_addr - base_addr;
        let suffix = over_size - prefix - aligned_size;
        let aligned_ptr = raw.with_addr(aligned_addr);

        if prefix > 0 {
            // SAFETY: `[raw, raw + prefix)` is an unused page-aligned prefix of the mapping.
            unsafe {
                let _ = munmap(raw, prefix);
            }
        }
        if suffix > 0 {
            // SAFETY: `[aligned_ptr + aligned_size, ... + suffix)` is an unused page-aligned suffix.
            unsafe {
                let tail = aligned_ptr.cast::<u8>().add(aligned_size).cast();
                let _ = munmap(tail, suffix);
            }
        }

        let ptr = NonNull::new(aligned_ptr.cast::<u8>()).ok_or(OsError::OsFailure)?;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if commit && aligned_size >= 2 * 1024 * 1024 {
            let advice = if ALLOW_THP.load(Ordering::Relaxed) {
                MADV_HUGEPAGE
            } else {
                MADV_NOHUGEPAGE
            };
            // SAFETY: `ptr` is a live `aligned_size`-byte anonymous mapping; THP hint is best-effort.
            unsafe {
                let _ = madvise(ptr.as_ptr().cast(), aligned_size, advice);
            }
        }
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
        numa_node: i32,
    ) -> Result<OsAllocInfo, OsError> {
        if size == 0 {
            return Err(OsError::InvalidSize);
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            const ONE_GIB: usize = 1usize << 30;
            const TWO_MIB: usize = 2usize << 20;
            if let Some(aligned_1g) = mi_core::align_up(size, ONE_GIB) {
                // SAFETY: `mmap` with `MAP_HUGETLB | MAP_HUGE_1GB` requests committed 1 GiB hugepages.
                let raw = unsafe {
                    mmap(
                        ptr::null_mut(),
                        aligned_1g,
                        PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS | MAP_HUGETLB | MAP_HUGE_1GB,
                        mmap_fd_tag(),
                        0,
                    )
                };
                if raw != MAP_FAILED {
                    if let Some(ptr) = NonNull::new(raw.cast::<u8>()) {
                        // SAFETY: `ptr` is a live `aligned_1g`-byte mapping.
                        unsafe { self.bind_numa_node(ptr, aligned_1g, numa_node) };
                        return Ok(OsAllocInfo {
                            ptr,
                            size: aligned_1g,
                            is_committed: true,
                            is_zero: true,
                            is_large: true,
                        });
                    }
                }
            }
            if let Some(aligned_2m) = mi_core::align_up(size, TWO_MIB) {
                // SAFETY: `mmap` with `MAP_HUGETLB | MAP_HUGE_2MB` requests committed 2 MiB hugepages.
                let raw = unsafe {
                    mmap(
                        ptr::null_mut(),
                        aligned_2m,
                        PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS | MAP_HUGETLB | MAP_HUGE_2MB,
                        mmap_fd_tag(),
                        0,
                    )
                };
                if raw != MAP_FAILED {
                    if let Some(ptr) = NonNull::new(raw.cast::<u8>()) {
                        // SAFETY: `ptr` is a live `aligned_2m`-byte mapping.
                        unsafe { self.bind_numa_node(ptr, aligned_2m, numa_node) };
                        return Ok(OsAllocInfo {
                            ptr,
                            size: aligned_2m,
                            is_committed: true,
                            is_zero: true,
                            is_large: true,
                        });
                    }
                }
            }
        }
        let _ = numa_node;
        Err(OsError::OutOfMemory)
    }

    unsafe fn free(&self, ptr: NonNull<u8>, size: usize, _align: usize) {
        let page = self.page_size();
        let aligned_size = mi_core::align_up(size, page).unwrap_or(size);
        if aligned_size == 0 {
            return;
        }
        // SAFETY: Caller guarantees `ptr` and `aligned_size` match a live `mmap` region.
        unsafe {
            let _ = munmap(ptr.as_ptr().cast(), aligned_size);
        }
    }

    unsafe fn decommit(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid page-aligned subrange.
        let rc = unsafe { madvise(ptr.as_ptr().cast(), size, MADV_DONTNEED) };
        if rc == 0 { Ok(()) } else { Err(OsError::OsFailure) }
    }

    unsafe fn recommit(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        // Ensure reserved (`PROT_NONE`) ranges become readable/writable.
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid page-aligned reserved range.
        unsafe { self.protect(ptr, size, OsProtect::ReadWrite) }
    }

    unsafe fn reset(&self, ptr: NonNull<u8>, size: usize) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid page-aligned subrange.
        if unsafe { madvise(ptr.as_ptr().cast(), size, MADV_FREE) } == 0 {
            Ok(())
        } else {
            // SAFETY: Fallback to `decommit` (`MADV_DONTNEED`) if `MADV_FREE` is unsupported.
            unsafe { self.decommit(ptr, size) }
        }
    }

    unsafe fn protect(&self, ptr: NonNull<u8>, size: usize, prot: OsProtect) -> Result<(), OsError> {
        if size == 0 {
            return Ok(());
        }
        let unix_prot = match prot {
            OsProtect::NoAccess => PROT_NONE,
            OsProtect::ReadWrite => PROT_READ | PROT_WRITE,
        };
        // SAFETY: Caller guarantees `[ptr, ptr + size)` is a valid page-aligned subrange.
        let rc = unsafe { mprotect(ptr.as_ptr().cast(), size, unix_prot) };
        if rc == 0 { Ok(()) } else { Err(OsError::OsFailure) }
    }

    fn clock_now_ms(&self) -> u64 {
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid writable `Timespec`.
        let rc = unsafe { clock_gettime(CLOCK_MONOTONIC, &raw mut ts) };
        if rc != 0 || ts.tv_sec < 0 || ts.tv_nsec < 0 {
            return 0;
        }
        (ts.tv_sec as u64)
            .saturating_mul(1000)
            .saturating_add((ts.tv_nsec as u64) / 1_000_000)
    }

    fn fill_random(&self, buf: &mut [u8]) -> Result<(), OsError> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let mut offset = 0usize;
            while offset < buf.len() {
                // SAFETY: `buf[offset..]` is a valid writable slice.
                let n = unsafe {
                    getrandom(
                        buf.as_mut_ptr().add(offset).cast(),
                        buf.len() - offset,
                        0,
                    )
                };
                if n <= 0 {
                    return Err(OsError::OsFailure);
                }
                offset += n as usize;
            }
            Ok(())
        }
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        {
            // SAFETY: `buf` is a valid writable slice.
            unsafe { arc4random_buf(buf.as_mut_ptr().cast(), buf.len()) };
            Ok(())
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd"
        )))]
        {
            let _ = buf;
            Err(OsError::OsFailure)
        }
    }

    fn current_thread_id(&self) -> usize {
        // SAFETY: `pthread_self()` is always safe to call.
        unsafe { pthread_self() }
    }

    fn current_numa_node(&self) -> i32 {
        #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            #[cfg(target_arch = "x86_64")]
            const SYS_GETCPU: c_long = 309;
            #[cfg(target_arch = "aarch64")]
            const SYS_GETCPU: c_long = 168;
            let mut cpu = 0u32;
            let mut node = 0u32;
            // SAFETY: `cpu` and `node` are valid writable stack `u32`s for `SYS_getcpu`.
            let rc = unsafe {
                syscall(
                    SYS_GETCPU,
                    &raw mut cpu,
                    &raw mut node,
                    ptr::null_mut::<c_void>(),
                )
            };
            if rc == 0 {
                return node as i32;
            }
        }
        0
    }

    fn set_allow_thp(&self, allow: bool) {
        ALLOW_THP.store(allow, Ordering::Relaxed);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // SAFETY: `PR_SET_THP_DISABLE` takes scalar arguments only.
            unsafe {
                let _ = prctl(PR_SET_THP_DISABLE, usize::from(!allow), 0, 0, 0);
            }
        }
    }

    fn set_os_tag(&self, tag: i32) {
        OS_TAG.store(tag, Ordering::Relaxed);
    }

    unsafe fn bind_numa_node(&self, ptr: NonNull<u8>, size: usize, numa_node: i32) {
        if numa_node < 0 || size == 0 || numa_node >= 64 {
            return;
        }
        #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            #[cfg(target_arch = "x86_64")]
            const SYS_MBIND: c_long = 237;
            #[cfg(target_arch = "aarch64")]
            const SYS_MBIND: c_long = 235;
            const MPOL_BIND: usize = 2;
            let mask: usize = 1usize << (numa_node as u32);
            // SAFETY: `ptr` and `size` form a valid mapping and `mask` is a 1-word nodemask.
            unsafe {
                let _ = syscall(
                    SYS_MBIND,
                    ptr.as_ptr().cast::<c_void>(),
                    size,
                    MPOL_BIND,
                    &raw const mask,
                    64usize,
                    0u32,
                );
            }
        }
        let _ = (ptr, size, numa_node);
    }
}
