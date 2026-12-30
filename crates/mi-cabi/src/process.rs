//! Process counters, callbacks, lifecycle, and subproc management.
use core::cell::Cell;
use core::mem::size_of;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use super::*;

pub type DeferredFree = extern "C" fn(bool, u64, *mut c_void);
pub type ErrorFun = extern "C" fn(c_int, *mut c_void);

static DEFERRED_FREE_FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static DEFERRED_FREE_ARG: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static DEFERRED_HEARTBEAT: AtomicU64 = AtomicU64::new(0);

static OUTPUT_FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static OUTPUT_ARG: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

static ERROR_FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static ERROR_ARG: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

std::thread_local! {
    #[allow(
        clippy::missing_const_for_thread_local,
        reason = "Cell<usize> uses const 0 initializer"
    )]
    static CURRENT_SUBPROC: Cell<usize> = const { Cell::new(0) };
}
#[cfg(windows)]
fn sample(v: &mut [usize; 8]) {
    #[repr(C)]
    #[derive(Default)]
    struct Memory {
        cb: u32,
        faults: u32,
        peak: usize,
        rss: usize,
        pools: [usize; 4],
        commit: usize,
        peak_commit: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn GetProcessTimes(
            h: *mut c_void,
            start: *mut u64,
            end: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
        fn GetSystemTimeAsFileTime(now: *mut u64);
        fn K32GetProcessMemoryInfo(h: *mut c_void, m: *mut Memory, size: u32) -> i32;
    }
    let (mut start, mut end, mut kernel, mut user, mut now) = (0, 0, 0, 0, 0);
    let mut m = Memory {
        cb: size_of::<Memory>() as u32,
        ..Memory::default()
    };
    // SAFETY: process pseudo-handle needs no close. FILETIME outputs are eight bytes and Memory matches PROCESS_MEMORY_COUNTERS.
    unsafe {
        let h = GetCurrentProcess();
        if GetProcessTimes(h, &mut start, &mut end, &mut kernel, &mut user) != 0 {
            GetSystemTimeAsFileTime(&mut now);
            v[0] = (now.saturating_sub(start) / 10000) as usize;
            v[1] = (user / 10000) as usize;
            v[2] = (kernel / 10000) as usize;
        }
        if K32GetProcessMemoryInfo(h, &mut m, m.cb) != 0 {
            v[3] = m.rss;
            v[4] = m.peak;
            v[7] = m.faults as usize;
        }
    }
}
#[cfg(any(target_os = "linux", target_os = "android"))]
fn sample(v: &mut [usize; 8]) {
    use std::io::Read;
    fn read<'a>(path: &str, b: &'a mut [u8]) -> Option<&'a str> {
        let n = std::fs::File::open(path).ok()?.read(b).ok()?;
        core::str::from_utf8(&b[..n]).ok()
    }
    let mut buf = [0u8; 8192];
    if let Some(status) = read("/proc/self/status", &mut buf) {
        for line in status.lines() {
            let mut fields = line.split_ascii_whitespace();
            let i = match fields.next() {
                Some("VmRSS:") => 3,
                Some("VmHWM:") => 4,
                _ => continue,
            };
            v[i] = fields
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0)
                .saturating_mul(1024);
        }
    }
    unsafe extern "C" {
        fn sysconf(name: c_int) -> c_long;
    }
    // SAFETY: Linux _SC_CLK_TCK takes no pointer arguments.
    let hz = unsafe { sysconf(2) };
    if hz <= 0 {
        return;
    }
    let ms = |ticks: u64| ticks.saturating_mul(1000) / (hz as u64);
    if let Some(stat) = read("/proc/self/stat", &mut buf).and_then(|s| s.rsplit_once(')')) {
        let field = |n: usize| {
            stat.1
                .split_ascii_whitespace()
                .nth(n - 3)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
        };
        v[1] = ms(field(14)) as usize;
        v[2] = ms(field(15)) as usize;
        v[7] = field(10).saturating_add(field(12)) as usize;
        let start = ms(field(22));
        if let Some(up) = read("/proc/uptime", &mut buf)
            .and_then(|s| s.split_ascii_whitespace().next())
            .and_then(|s| s.parse::<f64>().ok())
        {
            v[0] = ((up * 1000.0) as u64).saturating_sub(start) as usize;
        }
    }
}
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn sample(v: &mut [usize; 8]) {
    #[repr(C)]
    #[derive(Default)]
    struct Timeval {
        tv_sec: c_long,
        tv_usec: c_int,
    }
    #[repr(C)]
    #[derive(Default)]
    struct Rusage {
        ru_utime: Timeval,
        ru_stime: Timeval,
        ru_maxrss: c_long,
        ru_ixrss: c_long,
        ru_idrss: c_long,
        ru_isrss: c_long,
        ru_minflt: c_long,
        ru_majflt: c_long,
        ru_nswap: c_long,
        ru_inblock: c_long,
        ru_oublock: c_long,
        ru_msgsnd: c_long,
        ru_msgrcv: c_long,
        ru_nsignals: c_long,
        ru_nvcsw: c_long,
        ru_nivcsw: c_long,
    }
    #[repr(C)]
    #[derive(Default)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: [i32; 2],
        system_time: [i32; 2],
        policy: i32,
        suspend_count: i32,
    }
    #[repr(C)]
    struct Timespec {
        tv_sec: c_long,
        tv_nsec: c_long,
    }
    unsafe extern "C" {
        fn getrusage(who: c_int, usage: *mut Rusage) -> c_int;
        fn mach_task_self() -> u32;
        fn task_info(
            target_task: u32,
            flavor: c_int,
            task_info_out: *mut MachTaskBasicInfo,
            task_info_out_cnt: *mut u32,
        ) -> c_int;
        fn clock_gettime(clk_id: c_int, tp: *mut Timespec) -> c_int;
    }
    const RUSAGE_SELF: c_int = 0;
    const MACH_TASK_BASIC_INFO: c_int = 20;
    const CLOCK_MONOTONIC: c_int = 6;
    let mut ru = Rusage::default();
    // SAFETY: `ru` is a valid writable `Rusage` struct matching Darwin `getrusage`.
    if unsafe { getrusage(RUSAGE_SELF, &raw mut ru) } == 0 {
        let tv_ms = |tv: &Timeval| {
            (tv.tv_sec.max(0) as usize)
                .saturating_mul(1000)
                .saturating_add((tv.tv_usec.max(0) as usize) / 1000)
        };
        v[1] = tv_ms(&ru.ru_utime);
        v[2] = tv_ms(&ru.ru_stime);
        v[4] = ru.ru_maxrss.max(0) as usize;
        v[3] = v[4];
        v[7] = (ru.ru_minflt.max(0) as usize).saturating_add(ru.ru_majflt.max(0) as usize);
    }
    let mut info = MachTaskBasicInfo::default();
    let mut count = (size_of::<MachTaskBasicInfo>() / size_of::<i32>()) as u32;
    // SAFETY: `info` and `count` match Darwin `MACH_TASK_BASIC_INFO`.
    if unsafe { task_info(mach_task_self(), MACH_TASK_BASIC_INFO, &raw mut info, &raw mut count) } == 0 {
        v[3] = info.resident_size as usize;
        if info.resident_size_max > 0 {
            v[4] = (info.resident_size_max as usize).max(v[4]);
        }
    }
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `Timespec`.
    if unsafe { clock_gettime(CLOCK_MONOTONIC, &raw mut ts) } == 0 {
        v[0] = (ts.tv_sec.max(0) as usize)
            .saturating_mul(1000)
            .saturating_add((ts.tv_nsec.max(0) as usize) / 1_000_000);
    }
}
#[no_mangle]
pub unsafe extern "C" fn mi_process_info(
    elapsed: *mut usize,
    user: *mut usize,
    system: *mut usize,
    rss: *mut usize,
    peak: *mut usize,
    commit: *mut usize,
    peak_commit: *mut usize,
    faults: *mut usize,
) {
    let stats = global_detailed_stats().committed;
    let mut v = [0; 8];
    v[5] = stats.current.max(0) as usize;
    v[6] = stats.peak.max(stats.current).max(0) as usize;
    #[cfg(any(
        windows,
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))]
    sample(&mut v);
    for (out, value) in [
        elapsed,
        user,
        system,
        rss,
        peak,
        commit,
        peak_commit,
        faults,
    ]
    .into_iter()
    .zip(v)
    {
        if !out.is_null() {
            // SAFETY: each non-null C output points to one writable size_t.
            unsafe { out.write(value) }
        }
    }
}

#[no_mangle]
pub extern "C" fn mi_register_deferred_free(fun: Option<DeferredFree>, arg: *mut c_void) {
    let ptr = fun.map_or(ptr::null_mut(), |f| f as *mut c_void);
    DEFERRED_FREE_ARG.store(arg, Ordering::Release);
    DEFERRED_FREE_FN.store(ptr, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn mi_register_output(out: Option<Output>, arg: *mut c_void) {
    let ptr = out.map_or(ptr::null_mut(), |f| f as *mut c_void);
    OUTPUT_ARG.store(arg, Ordering::Release);
    OUTPUT_FN.store(ptr, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn mi_register_error(fun: Option<ErrorFun>, arg: *mut c_void) {
    let ptr = fun.map_or(ptr::null_mut(), |f| f as *mut c_void);
    ERROR_ARG.store(arg, Ordering::Release);
    ERROR_FN.store(ptr, Ordering::Release);
}

pub(crate) fn write_output(out: Option<Output>, arg: *mut c_void, text: &str) {
    let (cb, cb_arg) = if let Some(f) = out {
        (Some(f), arg)
    } else {
        let ptr = OUTPUT_FN.load(Ordering::Acquire);
        let registered_arg = OUTPUT_ARG.load(Ordering::Acquire);
        if ptr.is_null() {
            (None, ptr::null_mut())
        } else {
            // SAFETY: `ptr` was stored from a valid `Output` function pointer in `mi_register_output`.
            let f: Output = unsafe { core::mem::transmute(ptr) };
            (Some(f), registered_arg)
        }
    };

    if let Some(f) = cb {
        for chunk in text.as_bytes().chunks(255) {
            let mut buf = [0u8; 256];
            buf[..chunk.len()].copy_from_slice(chunk);
            f(buf.as_ptr().cast(), cb_arg);
        }
    } else {
        use std::io::Write;
        let _ = std::io::stderr().write_all(text.as_bytes());
    }
}

pub(crate) fn write_default_output(text: &str) {
    write_output(None, ptr::null_mut(), text);
}

pub(crate) fn invoke_deferred_free(force: bool) {
    let ptr = DEFERRED_FREE_FN.load(Ordering::Acquire);
    let arg = DEFERRED_FREE_ARG.load(Ordering::Acquire);
    let hb = DEFERRED_HEARTBEAT.fetch_add(1, Ordering::Relaxed);
    if !ptr.is_null() {
        // SAFETY: `ptr` was stored from a valid `DeferredFree` function pointer in `mi_register_deferred_free`.
        let f: DeferredFree = unsafe { core::mem::transmute(ptr) };
        f(force, hb, arg);
    }
}

pub(crate) fn report_error(err: c_int) {
    let ptr = ERROR_FN.load(Ordering::Acquire);
    let arg = ERROR_ARG.load(Ordering::Acquire);
    if !ptr.is_null() {
        // SAFETY: `ptr` was stored from a valid `ErrorFun` function pointer in `mi_register_error`.
        let f: ErrorFun = unsafe { core::mem::transmute(ptr) };
        f(err, arg);
    }
}

#[no_mangle]
pub extern "C" fn mi_process_init() {
    tls_init_process();
}

#[no_mangle]
pub extern "C" fn mi_process_done() {
    let _ = tls_collect(true);
}

#[no_mangle]
pub extern "C" fn mi_thread_init() {
    tls_init_thread();
}

#[no_mangle]
pub extern "C" fn mi_thread_done() {
    let _ = tls_collect(false);
}

#[no_mangle]
pub extern "C" fn mi_thread_set_in_threadpool() {
    tls_set_in_threadpool();
}

#[no_mangle]
pub extern "C" fn mi_subproc_main() -> *mut c_void {
    tls_subproc_main().cast()
}

#[no_mangle]
pub extern "C" fn mi_subproc_new() -> *mut c_void {
    tls_subproc_new().cast()
}

/// # Safety
/// `subproc` must be null or a live pointer returned by `mi_subproc_new`.
#[no_mangle]
pub unsafe extern "C" fn mi_subproc_delete(subproc: *mut c_void) {
    // SAFETY: caller guarantees `subproc` was allocated by `mi_subproc_new` and no threads remain attached.
    unsafe { tls_subproc_delete(subproc.cast()) };
}

/// # Safety
/// `subproc` must be null or a live pointer returned by `mi_subproc_new`.
#[no_mangle]
pub unsafe extern "C" fn mi_subproc_add_current_thread(subproc: *mut c_void) {
    // SAFETY: caller guarantees `subproc` is null or a live pointer returned by `mi_subproc_new`.
    unsafe { tls_subproc_add_current_thread(subproc.cast()) };
    let id = if subproc.is_null() {
        0
    } else {
        subproc.addr()
    };
    CURRENT_SUBPROC.with(|c| c.set(id));
}

pub(crate) fn current_subproc_id() -> usize {
    CURRENT_SUBPROC.with(Cell::get)
}

/// # Safety
/// `subproc_id` must be null or a live pointer returned by `mi_subproc_new`, and abandoned blocks must remain stable during callbacks.
#[no_mangle]
pub unsafe extern "C" fn mi_abandoned_visit_blocks(
    subproc_id: *mut c_void,
    heap_tag: c_int,
    visit_blocks: bool,
    visitor: Option<crate::heaps::Visit>,
    arg: *mut c_void,
) -> bool {
    let Some(f) = visitor else { return false };
    let sub_ptr = if subproc_id.is_null() {
        tls_subproc_main()
    } else {
        subproc_id.cast::<mi_alloc::tls::NativeSubproc>()
    };
    // SAFETY: `sub_ptr` is either the main `Subproc` or a live `Subproc` from `mi_subproc_new`,
    // and caller guarantees abandoned blocks remain stable throughout the visit callbacks.
    let ok = unsafe {
        (*sub_ptr).visit_abandoned_blocks(heap_tag, visit_blocks, |info, blk| {
            let area = crate::heaps::Area {
                blocks: info.blocks,
                reserved: info.reserved,
                committed: info.committed,
                used: info.used,
                block_size: info.block_size,
                full_block_size: info.full_block_size,
                heap_tag: info.heap_tag,
            };
            let size = if blk.is_null() { 0 } else { info.block_size };
            f(ptr::null(), &area, blk, size, arg)
        })
    };
    if !ok {
        return false;
    }
    if explicit::has_allocations() {
        let id = if subproc_id.is_null() {
            0
        } else {
            subproc_id.addr()
        };
        // SAFETY: caller guarantees abandoned blocks remain stable throughout the visit callbacks.
        return unsafe {
            explicit::visit_abandoned(id, heap_tag, |p, n, full, tag| {
                let area = crate::heaps::Area {
                    blocks: p,
                    reserved: n,
                    committed: n,
                    used: 1,
                    block_size: n,
                    full_block_size: full,
                    heap_tag: tag,
                };
                f(ptr::null(), &area, ptr::null_mut(), n, arg)
                    && (!visit_blocks || f(ptr::null(), &area, p, n, arg))
            })
        };
    }
    true
}
