//! Real benchmark comparing System allocator vs `VzAlloc` / `Theap` (throughput, p50/p95/p99, RSS).

use core::alloc::{GlobalAlloc, Layout};
use core::hint::black_box;
use std::alloc::System;
use std::sync::mpsc;
use std::time::Instant;

use mi_alloc::VzAlloc;
use mi_alloc::tls::{global_subproc_stats, tls_collect};

#[cfg(windows)]
fn current_rss_bytes() -> usize {
    use core::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    let mut pmc = ProcessMemoryCounters {
        cb: core::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle and `pmc` matches `pmc.cb`.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut pmc, pmc.cb) };
    if ok != 0 { pmc.working_set_size } else { 0 }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn current_rss_bytes() -> usize {
    use mi_sys::{NativeOsMemory, OsMemory};
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let Some(resident_pages) = statm
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<usize>().ok())
    else {
        return 0;
    };
    resident_pages.saturating_mul(NativeOsMemory::new().page_size())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
fn current_rss_bytes() -> usize {
    0
}

fn bench_single_thread<A: GlobalAlloc>(name: &str, alloc: &A, size: usize) {
    let layout = Layout::from_size_align(size, 8).expect("valid layout");
    // Warmup
    for _ in 0..10_000 {
        // SAFETY: `layout` has non-zero size and valid alignment; freed immediately.
        unsafe {
            let p = alloc.alloc(layout);
            black_box(p);
            alloc.dealloc(p, layout);
        }
    }

    let samples = 1_000usize;
    let batch = 1_000usize;
    let mut per_op_ns = Vec::with_capacity(samples);
    let t_total = Instant::now();
    for _ in 0..samples {
        let t0 = Instant::now();
        for _ in 0..batch {
            // SAFETY: `layout` is valid; `p` is immediately freed.
            unsafe {
                let p = alloc.alloc(layout);
                black_box(p);
                alloc.dealloc(p, layout);
            }
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        per_op_ns.push(elapsed_ns / batch as f64);
    }
    let total_secs = t_total.elapsed().as_secs_f64();
    let total_ops = (samples * batch) as f64;
    let mops = (total_ops / total_secs) / 1_000_000.0;

    per_op_ns.sort_by(f64::total_cmp);
    let p50 = per_op_ns[samples / 2];
    let p95 = per_op_ns[(samples * 95) / 100];
    let p99 = per_op_ns[(samples * 99) / 100];
    println!(
        "{name:<12} | {size:>4}B | {mops:>7.2} M ops/s | p50={p50:>6.2}ns p95={p95:>6.2}ns p99={p99:>6.2}ns"
    );
}

fn bench_mixed<A: GlobalAlloc>(name: &str, alloc: &A) {
    let layouts = [
        Layout::from_size_align(16, 8).unwrap(),
        Layout::from_size_align(64, 8).unwrap(),
        Layout::from_size_align(256, 8).unwrap(),
        Layout::from_size_align(1024, 8).unwrap(),
        Layout::from_size_align(4096, 8).unwrap(),
    ];
    let samples = 500usize;
    let batch = 1_000usize;
    let mut per_op_ns = Vec::with_capacity(samples);
    let t_total = Instant::now();
    for s in 0..samples {
        let t0 = Instant::now();
        for i in 0..batch {
            let layout = layouts[(s + i) % layouts.len()];
            // SAFETY: `layout` is valid; `p` is immediately freed.
            unsafe {
                let p = alloc.alloc(layout);
                black_box(p);
                alloc.dealloc(p, layout);
            }
        }
        per_op_ns.push(t0.elapsed().as_nanos() as f64 / batch as f64);
    }
    let total_secs = t_total.elapsed().as_secs_f64();
    let mops = ((samples * batch) as f64 / total_secs) / 1_000_000.0;
    per_op_ns.sort_by(f64::total_cmp);
    println!(
        "{name:<12} | mix  | {mops:>7.2} M ops/s | p50={:>6.2}ns p95={:>6.2}ns p99={:>6.2}ns",
        per_op_ns[samples / 2],
        per_op_ns[(samples * 95) / 100],
        per_op_ns[(samples * 99) / 100]
    );
}

#[derive(Copy, Clone)]
struct SendBlock(*mut u8);
// SAFETY: Ownership transfers from producer thread to consumer thread.
unsafe impl Send for SendBlock {}

fn bench_xthread<A: GlobalAlloc + Sync + 'static>(name: &str, alloc: &'static A) {
    let layout = Layout::from_size_align(64, 8).unwrap();
    let ops = 100_000usize;
    let (tx, rx) = mpsc::sync_channel::<SendBlock>(1024);

    let t0 = Instant::now();
    let prod = std::thread::spawn(move || {
        for _ in 0..ops {
            // SAFETY: `layout` is valid; ownership sent to consumer.
            let p = unsafe { alloc.alloc(layout) };
            tx.send(SendBlock(p)).unwrap();
        }
    });
    let cons = std::thread::spawn(move || {
        while let Ok(SendBlock(p)) = rx.recv() {
            // SAFETY: `p` was allocated by `alloc` with `layout`.
            unsafe { alloc.dealloc(p, layout) };
        }
    });
    prod.join().unwrap();
    cons.join().unwrap();
    let secs = t0.elapsed().as_secs_f64();
    println!(
        "{name:<12} | xthr | {:>7.2} M ops/s",
        (ops as f64 / secs) / 1_000_000.0
    );
}

static SYS: System = System;
static VZ: VzAlloc = VzAlloc;

fn bench_tight_live_set<A: GlobalAlloc>(name: &str, alloc: &A) {
    const COUNT_PER_CLASS: usize = 200_000;
    let sizes = [24usize, 40, 56];
    let mut blocks: Vec<(*mut u8, Layout)> = Vec::with_capacity(COUNT_PER_CLASS * sizes.len());

    let rss_before = current_rss_bytes();
    let t0 = Instant::now();
    for _ in 0..COUNT_PER_CLASS {
        for &size in &sizes {
            let layout = Layout::from_size_align(size, 8).unwrap();
            // SAFETY: `layout` is valid; freed below after measuring RSS.
            unsafe {
                let p = alloc.alloc(layout);
                assert!(!p.is_null());
                p.write(0xA5);
                blocks.push((p, layout));
            }
        }
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    let rss_live = current_rss_bytes();
    let delta_mib = rss_live.saturating_sub(rss_before) as f64 / (1024.0 * 1024.0);

    for (p, layout) in blocks {
        // SAFETY: `p` was allocated with `layout`.
        unsafe { alloc.dealloc(p, layout) };
    }
    let _ = tls_collect(true);
    println!(
        "{name:<12} | live(24/40/56 x {COUNT_PER_CLASS}) | {elapsed_ms:>6.2} ms | RSS delta={delta_mib:>6.2} MiB"
    );
}

fn main() {
    println!(
        "=== vzalloc Fase 6 Benchmark (System vs VzAlloc, tight-small-bins={}) ===",
        mi_core::TIGHT_SMALL_BINS
    );
    bench_single_thread("System", &SYS, 24);
    bench_single_thread("VzAlloc", &VZ, 24);
    bench_single_thread("System", &SYS, 40);
    bench_single_thread("VzAlloc", &VZ, 40);
    bench_single_thread("System", &SYS, 64);
    bench_single_thread("VzAlloc", &VZ, 64);
    bench_mixed("System", &SYS);
    bench_mixed("VzAlloc", &VZ);
    bench_xthread("System", &SYS);
    bench_xthread("VzAlloc", &VZ);
    bench_tight_live_set("VzAlloc", &VZ);

    // Peak 64 MiB + purge RSS check
    let rss_before = current_rss_bytes();
    let huge_layout = Layout::from_size_align(4 * 1024 * 1024, 64).unwrap();
    let mut ptrs = Vec::with_capacity(16);
    for _ in 0..16 {
        // SAFETY: `huge_layout` is valid; freed below.
        unsafe {
            let p = VZ.alloc(huge_layout);
            p.write_bytes(0x55, huge_layout.size());
            ptrs.push(p);
        }
    }
    let rss_peak = current_rss_bytes();
    for p in ptrs {
        // SAFETY: `p` was allocated with `huge_layout`.
        unsafe { VZ.dealloc(p, huge_layout) };
    }
    let purged = tls_collect(true);
    let rss_after = current_rss_bytes();
    let stats = global_subproc_stats();
    println!(
        "RSS (MiB): before={:.2}, peak={:.2}, after={:.2} | purged_bytes={} | huge_live={}",
        rss_before as f64 / (1024.0 * 1024.0),
        rss_peak as f64 / (1024.0 * 1024.0),
        rss_after as f64 / (1024.0 * 1024.0),
        purged + stats.purged_bytes,
        stats.huge_alloc_bytes
    );
}
