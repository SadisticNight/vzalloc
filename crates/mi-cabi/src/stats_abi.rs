//! C ABI exports for `mimalloc-stats.h` (`mi_stats_get`, `mi_stats_get_json`).

use core::ffi::c_char;
use core::fmt::Write as _;
use core::mem::{size_of, zeroed};
use core::ptr;
use std::string::String;

use mi_alloc::tls::global_detailed_stats;
use mi_alloc::StatCounter;

use crate::mi_malloc;

pub const MI_STAT_VERSION: usize = 1;
pub const MI_STAT_BIN_COUNT: usize = mi_core::BIN_HUGE + 1;

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MiStatCount {
    pub total: i64,
    pub peak: i64,
    pub current: i64,
}

impl From<StatCounter> for MiStatCount {
    #[inline]
    fn from(s: StatCounter) -> Self {
        Self {
            total: s.total,
            peak: s.peak,
            current: s.current,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MiStatCounter {
    pub total: i64,
}

#[repr(C)]
pub struct MiStatsC {
    pub size: usize,
    pub version: usize,

    pub pages: MiStatCount,
    pub reserved: MiStatCount,
    pub committed: MiStatCount,
    pub reset: MiStatCount,
    pub purged: MiStatCount,
    pub page_committed: MiStatCount,
    pub pages_abandoned: MiStatCount,
    pub threads: MiStatCount,
    pub malloc_normal: MiStatCount,
    pub malloc_huge: MiStatCount,
    pub malloc_requested: MiStatCount,

    pub segments: MiStatCount,
    pub segments_abandoned: MiStatCount,
    pub segments_cache: MiStatCount,
    pub _segments_reserved: MiStatCount,

    pub pages_extended: MiStatCount,
    pub pages_retire: MiStatCount,
    pub page_searches: MiStatCount,

    pub mmap_calls: MiStatCounter,
    pub commit_calls: MiStatCounter,
    pub reset_calls: MiStatCounter,
    pub purge_calls: MiStatCounter,
    pub arena_count: MiStatCounter,
    pub malloc_normal_count: MiStatCounter,
    pub malloc_huge_count: MiStatCounter,
    pub malloc_guarded_count: MiStatCounter,
    pub arena_rollback_count: MiStatCounter,
    pub arena_purges: MiStatCounter,
    pub pages_reclaim_on_alloc: MiStatCounter,
    pub pages_reclaim_on_free: MiStatCounter,
    pub pages_reabandon_full: MiStatCounter,
    pub pages_unabandon_busy_wait: MiStatCounter,

    pub malloc_bins: [MiStatCount; MI_STAT_BIN_COUNT],
    pub page_bins: [MiStatCount; MI_STAT_BIN_COUNT],
}

fn collect_stats_c(reported_size: usize) -> MiStatsC {
    let snap = global_detailed_stats();
    // SAFETY: `MiStatsC` is a `#[repr(C)]` plain-old-data struct of integers.
    let mut out: MiStatsC = unsafe { zeroed() };
    out.size = reported_size;
    out.version = MI_STAT_VERSION;
    out.pages = snap.pages.into();
    out.reserved = snap.reserved.into();
    out.committed = snap.committed.into();
    out.purged = MiStatCount {
        total: snap.purged.total,
        peak: snap.purged.total,
        current: 0,
    };
    out.pages_abandoned = snap.pages_abandoned.into();
    out.threads = snap.threads.into();
    out.malloc_normal = snap.malloc_normal.into();
    out.malloc_huge = snap.malloc_huge.into();
    out.malloc_requested = snap.malloc_requested.into();
    out.arena_count = MiStatCounter {
        total: snap.arenas.total,
    };
    out.malloc_guarded_count = MiStatCounter {
        total: snap.guarded_allocs.total,
    };
    out.pages_reclaim_on_alloc = MiStatCounter {
        total: snap.pages_reclaimed.total,
    };
    for (dst, &src) in out.malloc_bins.iter_mut().zip(snap.malloc_bins.iter()) {
        *dst = src.into();
    }
    out
}

/// # Safety
/// If `stats` is non-null, it must be writable for `stats_size` bytes.
#[no_mangle]
pub unsafe extern "C" fn mi_stats_get(stats_size: usize, stats: *mut MiStatsC) -> bool {
    if stats.is_null() || stats_size < 2 * size_of::<usize>() {
        return false;
    }
    let filled = collect_stats_c(stats_size);
    let src_bytes = (&raw const filled).cast::<u8>();
    let dst_bytes = stats.cast::<u8>();
    let copy_len = stats_size.min(size_of::<MiStatsC>());
    // SAFETY: Caller guarantees `stats` is writable for `stats_size` bytes; `copy_len <= size_of::<MiStatsC>()`.
    unsafe {
        ptr::copy_nonoverlapping(src_bytes, dst_bytes, copy_len);
        if stats_size > size_of::<MiStatsC>() {
            ptr::write_bytes(dst_bytes.add(copy_len), 0, stats_size - copy_len);
        }
    }
    true
}

fn write_counter_json(buf: &mut String, name: &str, c: StatCounter, trailing_comma: bool) {
    let _ = write!(
        buf,
        "\"{}\":{{\"total\":{},\"peak\":{},\"current\":{}}}{}",
        name,
        c.total,
        c.peak,
        c.current,
        if trailing_comma { "," } else { "" }
    );
}

/// # Safety
/// If `buf` is non-null, it must be writable for `buf_size` bytes.
#[no_mangle]
pub unsafe extern "C" fn mi_stats_get_json(buf_size: usize, buf: *mut c_char) -> *mut c_char {
    let snap = global_detailed_stats();
    let mut json = String::with_capacity(2048);
    let _ = write!(json, "{{\"version\":{MI_STAT_VERSION},");
    write_counter_json(&mut json, "pages", snap.pages, true);
    write_counter_json(&mut json, "reserved", snap.reserved, true);
    write_counter_json(&mut json, "committed", snap.committed, true);
    let _ = write!(json, "\"purged\":{{\"total\":{}}},", snap.purged.total);
    write_counter_json(&mut json, "arenas", snap.arenas, true);
    write_counter_json(&mut json, "malloc_normal", snap.malloc_normal, true);
    write_counter_json(&mut json, "malloc_huge", snap.malloc_huge, true);
    write_counter_json(&mut json, "malloc_requested", snap.malloc_requested, true);
    write_counter_json(&mut json, "threads", snap.threads, true);
    write_counter_json(&mut json, "pages_abandoned", snap.pages_abandoned, true);
    let _ = write!(
        json,
        "\"pages_reclaimed\":{{\"total\":{}}},",
        snap.pages_reclaimed.total
    );
    let _ = write!(
        json,
        "\"guarded_allocs\":{{\"total\":{}}},",
        snap.guarded_allocs.total
    );
    json.push_str("\"malloc_bins\":[");
    for (i, &bin) in snap.malloc_bins.iter().enumerate() {
        let _ = write!(
            json,
            "{{\"bin\":{i},\"total\":{},\"peak\":{},\"current\":{}}}{}",
            bin.total,
            bin.peak,
            bin.current,
            if i + 1 < snap.malloc_bins.len() {
                ","
            } else {
                ""
            }
        );
    }
    json.push_str("]}");

    let bytes = json.as_bytes();
    if buf.is_null() {
        let Some(alloc_len) = bytes.len().checked_add(1) else {
            return ptr::null_mut();
        };
        let out = mi_malloc(alloc_len).cast::<c_char>();
        if out.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `out` was freshly allocated for `bytes.len() + 1` bytes.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), bytes.len());
            out.add(bytes.len()).write(0);
        }
        return out;
    }

    if buf_size == 0 {
        return ptr::null_mut();
    }
    let copy_len = bytes.len().min(buf_size - 1);
    // SAFETY: Caller guarantees `buf` is writable for `buf_size` bytes and `copy_len < buf_size`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast::<u8>(), copy_len);
        buf.add(copy_len).write(0);
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of};

    #[test]
    fn c_abi_stats_layout_matches_header() {
        assert_eq!(size_of::<MiStatCount>(), 24);
        assert_eq!(align_of::<MiStatCount>(), 8);
        assert_eq!(size_of::<MiStatCounter>(), 8);
        assert_eq!(offset_of!(MiStatsC, pages), 2 * size_of::<usize>());
        assert_eq!(
            offset_of!(MiStatsC, mmap_calls),
            2 * size_of::<usize>() + 18 * 24
        );
        assert_eq!(
            offset_of!(MiStatsC, malloc_bins),
            2 * size_of::<usize>() + 18 * 24 + 14 * 8
        );
        assert_eq!(
            offset_of!(MiStatsC, page_bins),
            2 * size_of::<usize>() + 18 * 24 + 14 * 8 + MI_STAT_BIN_COUNT * 24
        );
        assert_eq!(
            size_of::<MiStatsC>(),
            2 * size_of::<usize>() + 18 * 24 + 14 * 8 + 2 * MI_STAT_BIN_COUNT * 24
        );
    }
}
