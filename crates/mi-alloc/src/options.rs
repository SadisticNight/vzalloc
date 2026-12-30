//! Runtime options and `MIMALLOC_*` environment variable parser (`src/util/options.c`).

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicI64, Ordering};

use mi_sys::OsMemory;

use crate::subproc::Subproc;

/// Total number of supported [`MiOption`] variants.
pub const OPTION_COUNT: usize = 42;

/// Allocator configuration options mirroring `mi_option_t`.
#[repr(usize)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MiOption {
    ShowErrors = 0,
    ShowStats = 1,
    Verbose = 2,
    EagerCommit = 3,
    PurgeDelay = 4,
    PurgeDecommits = 5,
    AllowLargeOsPages = 6,
    ReserveHugeOsPages = 7,
    MaxErrors = 8,
    MaxWarnings = 9,
    GuardedSampleRate = 10,
    GuardedSampleSeed = 11,
    Secure = 12,
    ProfileSamplePeriod = 13,
    HighWaterMarkBytes = 14,
    ArenaEagerCommit = 15,
    ReserveHugeOsPagesAt = 16,
    ReserveOsMemory = 17,
    DeprecatedSegmentCache = 18,
    DeprecatedPageReset = 19,
    AbandonedPagePurge = 20,
    DeprecatedSegmentReset = 21,
    EagerCommitDelay = 22,
    UseNumaNodes = 23,
    DisallowOsAlloc = 24,
    OsTag = 25,
    MaxSegmentReclaim = 26,
    DestroyOnExit = 27,
    ArenaReserve = 28,
    ArenaPurgeMult = 29,
    PurgeExtendDelay = 30,
    AbandonedReclaimOnFree = 31,
    DisallowArenaAlloc = 32,
    RetryOnOom = 33,
    VisitAbandoned = 34,
    GuardedMin = 35,
    GuardedMax = 36,
    GuardedPrecise = 37,
    TargetSegmentsPerThread = 38,
    GenericCollect = 39,
    AllowThp = 40,
    DeprecatedEagerRegionCommit = 41,
}

const ALL_OPTIONS: [MiOption; OPTION_COUNT] = [
    MiOption::ShowErrors,
    MiOption::ShowStats,
    MiOption::Verbose,
    MiOption::EagerCommit,
    MiOption::PurgeDelay,
    MiOption::PurgeDecommits,
    MiOption::AllowLargeOsPages,
    MiOption::ReserveHugeOsPages,
    MiOption::MaxErrors,
    MiOption::MaxWarnings,
    MiOption::GuardedSampleRate,
    MiOption::GuardedSampleSeed,
    MiOption::Secure,
    MiOption::ProfileSamplePeriod,
    MiOption::HighWaterMarkBytes,
    MiOption::ArenaEagerCommit,
    MiOption::ReserveHugeOsPagesAt,
    MiOption::ReserveOsMemory,
    MiOption::DeprecatedSegmentCache,
    MiOption::DeprecatedPageReset,
    MiOption::AbandonedPagePurge,
    MiOption::DeprecatedSegmentReset,
    MiOption::EagerCommitDelay,
    MiOption::UseNumaNodes,
    MiOption::DisallowOsAlloc,
    MiOption::OsTag,
    MiOption::MaxSegmentReclaim,
    MiOption::DestroyOnExit,
    MiOption::ArenaReserve,
    MiOption::ArenaPurgeMult,
    MiOption::PurgeExtendDelay,
    MiOption::AbandonedReclaimOnFree,
    MiOption::DisallowArenaAlloc,
    MiOption::RetryOnOom,
    MiOption::VisitAbandoned,
    MiOption::GuardedMin,
    MiOption::GuardedMax,
    MiOption::GuardedPrecise,
    MiOption::TargetSegmentsPerThread,
    MiOption::GenericCollect,
    MiOption::AllowThp,
    MiOption::DeprecatedEagerRegionCommit,
];

/// Returns the `MIMALLOC_*` environment variable name for `opt`.
#[must_use]
pub const fn option_env_name(opt: MiOption) -> &'static str {
    match opt {
        MiOption::ShowErrors => "MIMALLOC_SHOW_ERRORS",
        MiOption::ShowStats => "MIMALLOC_SHOW_STATS",
        MiOption::Verbose => "MIMALLOC_VERBOSE",
        MiOption::EagerCommit => "MIMALLOC_EAGER_COMMIT",
        MiOption::PurgeDelay => "MIMALLOC_PURGE_DELAY",
        MiOption::PurgeDecommits => "MIMALLOC_PURGE_DECOMMITS",
        MiOption::AllowLargeOsPages => "MIMALLOC_ALLOW_LARGE_OS_PAGES",
        MiOption::ReserveHugeOsPages => "MIMALLOC_RESERVE_HUGE_OS_PAGES",
        MiOption::MaxErrors => "MIMALLOC_MAX_ERRORS",
        MiOption::MaxWarnings => "MIMALLOC_MAX_WARNINGS",
        MiOption::GuardedSampleRate => "MIMALLOC_GUARDED_SAMPLE_RATE",
        MiOption::GuardedSampleSeed => "MIMALLOC_GUARDED_SAMPLE_SEED",
        MiOption::Secure => "MIMALLOC_SECURE",
        MiOption::ProfileSamplePeriod => "MIMALLOC_PROFILE_SAMPLE_PERIOD",
        MiOption::HighWaterMarkBytes => "MIMALLOC_HIGH_WATER_MARK",
        MiOption::ArenaEagerCommit => "MIMALLOC_ARENA_EAGER_COMMIT",
        MiOption::ReserveHugeOsPagesAt => "MIMALLOC_RESERVE_HUGE_OS_PAGES_AT",
        MiOption::ReserveOsMemory => "MIMALLOC_RESERVE_OS_MEMORY",
        MiOption::DeprecatedSegmentCache => "MIMALLOC_DEPRECATED_SEGMENT_CACHE",
        MiOption::DeprecatedPageReset => "MIMALLOC_DEPRECATED_PAGE_RESET",
        MiOption::AbandonedPagePurge => "MIMALLOC_ABANDONED_PAGE_PURGE",
        MiOption::DeprecatedSegmentReset => "MIMALLOC_DEPRECATED_SEGMENT_RESET",
        MiOption::EagerCommitDelay => "MIMALLOC_EAGER_COMMIT_DELAY",
        MiOption::UseNumaNodes => "MIMALLOC_USE_NUMA_NODES",
        MiOption::DisallowOsAlloc => "MIMALLOC_DISALLOW_OS_ALLOC",
        MiOption::OsTag => "MIMALLOC_OS_TAG",
        MiOption::MaxSegmentReclaim => "MIMALLOC_MAX_SEGMENT_RECLAIM",
        MiOption::DestroyOnExit => "MIMALLOC_DESTROY_ON_EXIT",
        MiOption::ArenaReserve => "MIMALLOC_ARENA_RESERVE",
        MiOption::ArenaPurgeMult => "MIMALLOC_ARENA_PURGE_MULT",
        MiOption::PurgeExtendDelay => "MIMALLOC_PURGE_EXTEND_DELAY",
        MiOption::AbandonedReclaimOnFree => "MIMALLOC_ABANDONED_RECLAIM_ON_FREE",
        MiOption::DisallowArenaAlloc => "MIMALLOC_DISALLOW_ARENA_ALLOC",
        MiOption::RetryOnOom => "MIMALLOC_RETRY_ON_OOM",
        MiOption::VisitAbandoned => "MIMALLOC_VISIT_ABANDONED",
        MiOption::GuardedMin => "MIMALLOC_GUARDED_MIN",
        MiOption::GuardedMax => "MIMALLOC_GUARDED_MAX",
        MiOption::GuardedPrecise => "MIMALLOC_GUARDED_PRECISE",
        MiOption::TargetSegmentsPerThread => "MIMALLOC_TARGET_SEGMENTS_PER_THREAD",
        MiOption::GenericCollect => "MIMALLOC_GENERIC_COLLECT",
        MiOption::AllowThp => "MIMALLOC_ALLOW_THP",
        MiOption::DeprecatedEagerRegionCommit => "MIMALLOC_DEPRECATED_EAGER_REGION_COMMIT",
    }
}

/// Returns the lowercase option name for `opt` (`mi_options_print`).
#[must_use]
pub const fn option_name(opt: MiOption) -> &'static str {
    match opt {
        MiOption::ShowErrors => "show_errors",
        MiOption::ShowStats => "show_stats",
        MiOption::Verbose => "verbose",
        MiOption::EagerCommit => "eager_commit",
        MiOption::PurgeDelay => "purge_delay",
        MiOption::PurgeDecommits => "purge_decommits",
        MiOption::AllowLargeOsPages => "allow_large_os_pages",
        MiOption::ReserveHugeOsPages => "reserve_huge_os_pages",
        MiOption::MaxErrors => "max_errors",
        MiOption::MaxWarnings => "max_warnings",
        MiOption::GuardedSampleRate => "guarded_sample_rate",
        MiOption::GuardedSampleSeed => "guarded_sample_seed",
        MiOption::Secure => "secure",
        MiOption::ProfileSamplePeriod => "profile_sample_period",
        MiOption::HighWaterMarkBytes => "high_water_mark",
        MiOption::ArenaEagerCommit => "arena_eager_commit",
        MiOption::ReserveHugeOsPagesAt => "reserve_huge_os_pages_at",
        MiOption::ReserveOsMemory => "reserve_os_memory",
        MiOption::DeprecatedSegmentCache => "deprecated_segment_cache",
        MiOption::DeprecatedPageReset => "deprecated_page_reset",
        MiOption::AbandonedPagePurge => "abandoned_page_purge",
        MiOption::DeprecatedSegmentReset => "deprecated_segment_reset",
        MiOption::EagerCommitDelay => "eager_commit_delay",
        MiOption::UseNumaNodes => "use_numa_nodes",
        MiOption::DisallowOsAlloc => "disallow_os_alloc",
        MiOption::OsTag => "os_tag",
        MiOption::MaxSegmentReclaim => "max_segment_reclaim",
        MiOption::DestroyOnExit => "destroy_on_exit",
        MiOption::ArenaReserve => "arena_reserve",
        MiOption::ArenaPurgeMult => "arena_purge_mult",
        MiOption::PurgeExtendDelay => "purge_extend_delay",
        MiOption::AbandonedReclaimOnFree => "abandoned_reclaim_on_free",
        MiOption::DisallowArenaAlloc => "disallow_arena_alloc",
        MiOption::RetryOnOom => "retry_on_oom",
        MiOption::VisitAbandoned => "visit_abandoned",
        MiOption::GuardedMin => "guarded_min",
        MiOption::GuardedMax => "guarded_max",
        MiOption::GuardedPrecise => "guarded_precise",
        MiOption::TargetSegmentsPerThread => "target_segments_per_thread",
        MiOption::GenericCollect => "generic_collect",
        MiOption::AllowThp => "allow_thp",
        MiOption::DeprecatedEagerRegionCommit => "deprecated_eager_region_commit",
    }
}

/// Returns the default value for `opt`.
#[must_use]
pub const fn option_default(opt: MiOption) -> i64 {
    match opt {
        MiOption::PurgeDelay => 10,
        MiOption::PurgeDecommits => 1,
        MiOption::MaxErrors | MiOption::MaxWarnings => 16,
        MiOption::EagerCommitDelay => 1,
        MiOption::OsTag => 100,
        MiOption::MaxSegmentReclaim => 10,
        MiOption::ArenaReserve => 1024 * 1024,
        MiOption::ArenaPurgeMult => 10,
        MiOption::ArenaEagerCommit => 2,
        MiOption::AbandonedReclaimOnFree => 1,
        MiOption::RetryOnOom => 400,
        MiOption::GenericCollect => 10_000,
        MiOption::AllowThp => 1,
        MiOption::PurgeExtendDelay => 1,
        MiOption::ShowErrors
        | MiOption::ShowStats
        | MiOption::Verbose
        | MiOption::EagerCommit
        | MiOption::AllowLargeOsPages
        | MiOption::ReserveHugeOsPages
        | MiOption::GuardedSampleRate
        | MiOption::GuardedSampleSeed
        | MiOption::Secure
        | MiOption::ProfileSamplePeriod
        | MiOption::HighWaterMarkBytes
        | MiOption::ReserveHugeOsPagesAt
        | MiOption::ReserveOsMemory
        | MiOption::DeprecatedSegmentCache
        | MiOption::DeprecatedPageReset
        | MiOption::AbandonedPagePurge
        | MiOption::DeprecatedSegmentReset
        | MiOption::UseNumaNodes
        | MiOption::DisallowOsAlloc
        | MiOption::DestroyOnExit
        | MiOption::DisallowArenaAlloc
        | MiOption::VisitAbandoned
        | MiOption::GuardedMin
        | MiOption::GuardedMax
        | MiOption::GuardedPrecise
        | MiOption::TargetSegmentsPerThread
        | MiOption::DeprecatedEagerRegionCommit => 0,
    }
}

const fn init_option_values() -> [AtomicI64; OPTION_COUNT] {
    [
        AtomicI64::new(option_default(MiOption::ShowErrors)),
        AtomicI64::new(option_default(MiOption::ShowStats)),
        AtomicI64::new(option_default(MiOption::Verbose)),
        AtomicI64::new(option_default(MiOption::EagerCommit)),
        AtomicI64::new(option_default(MiOption::PurgeDelay)),
        AtomicI64::new(option_default(MiOption::PurgeDecommits)),
        AtomicI64::new(option_default(MiOption::AllowLargeOsPages)),
        AtomicI64::new(option_default(MiOption::ReserveHugeOsPages)),
        AtomicI64::new(option_default(MiOption::MaxErrors)),
        AtomicI64::new(option_default(MiOption::MaxWarnings)),
        AtomicI64::new(option_default(MiOption::GuardedSampleRate)),
        AtomicI64::new(option_default(MiOption::GuardedSampleSeed)),
        AtomicI64::new(option_default(MiOption::Secure)),
        AtomicI64::new(option_default(MiOption::ProfileSamplePeriod)),
        AtomicI64::new(option_default(MiOption::HighWaterMarkBytes)),
        AtomicI64::new(option_default(MiOption::ArenaEagerCommit)),
        AtomicI64::new(option_default(MiOption::ReserveHugeOsPagesAt)),
        AtomicI64::new(option_default(MiOption::ReserveOsMemory)),
        AtomicI64::new(option_default(MiOption::DeprecatedSegmentCache)),
        AtomicI64::new(option_default(MiOption::DeprecatedPageReset)),
        AtomicI64::new(option_default(MiOption::AbandonedPagePurge)),
        AtomicI64::new(option_default(MiOption::DeprecatedSegmentReset)),
        AtomicI64::new(option_default(MiOption::EagerCommitDelay)),
        AtomicI64::new(option_default(MiOption::UseNumaNodes)),
        AtomicI64::new(option_default(MiOption::DisallowOsAlloc)),
        AtomicI64::new(option_default(MiOption::OsTag)),
        AtomicI64::new(option_default(MiOption::MaxSegmentReclaim)),
        AtomicI64::new(option_default(MiOption::DestroyOnExit)),
        AtomicI64::new(option_default(MiOption::ArenaReserve)),
        AtomicI64::new(option_default(MiOption::ArenaPurgeMult)),
        AtomicI64::new(option_default(MiOption::PurgeExtendDelay)),
        AtomicI64::new(option_default(MiOption::AbandonedReclaimOnFree)),
        AtomicI64::new(option_default(MiOption::DisallowArenaAlloc)),
        AtomicI64::new(option_default(MiOption::RetryOnOom)),
        AtomicI64::new(option_default(MiOption::VisitAbandoned)),
        AtomicI64::new(option_default(MiOption::GuardedMin)),
        AtomicI64::new(option_default(MiOption::GuardedMax)),
        AtomicI64::new(option_default(MiOption::GuardedPrecise)),
        AtomicI64::new(option_default(MiOption::TargetSegmentsPerThread)),
        AtomicI64::new(option_default(MiOption::GenericCollect)),
        AtomicI64::new(option_default(MiOption::AllowThp)),
        AtomicI64::new(option_default(MiOption::DeprecatedEagerRegionCommit)),
    ]
}

static OPTION_VALUES: [AtomicI64; OPTION_COUNT] = init_option_values();
static OPTION_INITIALIZED: [AtomicBool; OPTION_COUNT] =
    [const { AtomicBool::new(false) }; OPTION_COUNT];
static ERROR_COUNT: AtomicI64 = AtomicI64::new(0);
static WARNING_COUNT: AtomicI64 = AtomicI64::new(0);

/// Parses an environment option string (`1`/`true`/`yes`/`on`, `0`/`false`/`no`/`off`, or signed integer).
#[must_use]
pub fn parse_option_str(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("yes")
        || trimmed.eq_ignore_ascii_case("on")
    {
        return Some(1);
    }
    if trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("no")
        || trimmed.eq_ignore_ascii_case("off")
    {
        return Some(0);
    }
    trimmed.parse::<i64>().ok()
}

/// Returns the current value of `opt` (`mi_option_get`).
#[inline]
#[must_use]
pub fn option_get(opt: MiOption) -> i64 {
    OPTION_VALUES[opt as usize].load(Ordering::Relaxed)
}

/// Returns the byte-size value of `opt` (`mi_option_get_size`).
#[inline]
#[must_use]
pub fn option_get_size(opt: MiOption) -> usize {
    match opt {
        MiOption::ReserveOsMemory | MiOption::ArenaReserve => {
            mi_core::option_kib_to_bytes(option_get(opt))
        }
        _ => option_get(opt).max(0) as usize,
    }
}

/// Returns the value of `opt` clamped to `[min_val, max_val]` (`mi_option_get_clamp`).
#[inline]
#[must_use]
pub fn option_get_clamp(opt: MiOption, min_val: i64, max_val: i64) -> i64 {
    mi_core::option_clamp(option_get(opt), min_val, max_val)
}

/// Returns `true` if `opt` is non-zero (`mi_option_is_enabled`).
#[inline]
#[must_use]
pub fn option_is_enabled(opt: MiOption) -> bool {
    option_get(opt) != 0
}

/// Unconditionally sets `opt` to `value` (`mi_option_set`).
pub fn option_set(opt: MiOption, value: i64) {
    let idx = opt as usize;
    OPTION_VALUES[idx].store(value, Ordering::Relaxed);
    OPTION_INITIALIZED[idx].store(true, Ordering::Release);
}

/// Sets `opt` to `value` only if it has not yet been explicitly initialized (`mi_option_set_default`).
pub fn option_set_default(opt: MiOption, value: i64) {
    let idx = opt as usize;
    if OPTION_INITIALIZED[idx]
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        OPTION_VALUES[idx].store(value, Ordering::Relaxed);
    }
}

/// Enables or disables boolean option `opt` (`mi_option_set_enabled`).
pub fn option_set_enabled(opt: MiOption, enable: bool) {
    option_set(opt, i64::from(enable));
}

/// Sets boolean option `opt` default (`mi_option_set_enabled_default`).
pub fn option_set_enabled_default(opt: MiOption, enable: bool) {
    option_set_default(opt, i64::from(enable));
}

/// Enables boolean option `opt` (`mi_option_enable`).
pub fn option_enable(opt: MiOption) {
    option_set(opt, 1);
}

/// Disables boolean option `opt` (`mi_option_disable`).
pub fn option_disable(opt: MiOption) {
    option_set(opt, 0);
}

/// Formats all runtime options and their current values (`mi_options_print`).
pub fn format_options_report(w: &mut impl fmt::Write) -> fmt::Result {
    for opt in ALL_OPTIONS {
        writeln!(w, "option {}: {}", option_name(opt), option_get(opt))?;
    }
    Ok(())
}

fn try_consume_slot(counter: &AtomicI64, max_opt: MiOption) -> bool {
    let max = option_get(max_opt);
    if max < 0 {
        return true;
    }
    if max == 0 {
        return false;
    }
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
            (cur < max).then_some(cur + 1)
        })
        .is_ok()
}

/// Consumes one error diagnostic slot if below `MaxErrors`.
#[must_use]
pub fn try_consume_error_slot() -> bool {
    try_consume_slot(&ERROR_COUNT, MiOption::MaxErrors)
}

/// Consumes one warning diagnostic slot if below `MaxWarnings`.
#[must_use]
pub fn try_consume_warning_slot() -> bool {
    try_consume_slot(&WARNING_COUNT, MiOption::MaxWarnings)
}

/// Resets diagnostic error and warning counters to zero.
pub fn reset_diagnostic_counts() {
    ERROR_COUNT.store(0, Ordering::Relaxed);
    WARNING_COUNT.store(0, Ordering::Relaxed);
}

/// Reads all `MIMALLOC_*` environment variables and applies them via [`option_set_default`].
#[cfg(feature = "std")]
pub fn options_init_from_env() {
    for opt in ALL_OPTIONS {
        if let Some(parsed) = env_number(option_env_name(opt)) {
            option_set_default(opt, parsed);
        }
    }
}

// OnceLock initialization must never allocate through GlobalAlloc.
#[cfg(feature = "std")]
fn env_number(name: &str) -> Option<i64> {
    let mut key = [0u8; 64];
    key.get_mut(..name.len())?.copy_from_slice(name.as_bytes());
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetEnvironmentVariableA(key: *const u8, buf: *mut u8, len: u32) -> u32;
        }
        let mut buf = [0u8; 64];
        // SAFETY: fixed ASCII option names fit with a NUL, and the output length matches the buffer.
        let len =
            unsafe { GetEnvironmentVariableA(key.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        parse_option_str(core::str::from_utf8(buf.get(..len as usize)?).ok()?)
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn getenv(key: *const u8) -> *const core::ffi::c_char;
        }
        // SAFETY: fixed NUL-terminated key. Unix environment mutation requires exclusive access.
        let p = unsafe { getenv(key.as_ptr()) };
        if p.is_null() {
            return None;
        }
        // SAFETY: getenv returns a terminated string consumed before any subsequent environment call.
        parse_option_str(unsafe { core::ffi::CStr::from_ptr(p) }.to_str().ok()?)
    }
    #[cfg(not(any(unix, windows)))]
    None
}

/// Apply arena, security and profiling policies before creating thread heaps.
pub fn apply_options_to_subproc<M: OsMemory>(subproc: &Subproc<M>) {
    let raw_purge_delay = option_get(MiOption::PurgeDelay);
    if raw_purge_delay < 0 {
        subproc.set_purge_disabled(true);
        subproc.set_purge_delay_ms(0);
    } else {
        subproc.set_purge_disabled(false);
        subproc.set_purge_delay_ms(raw_purge_delay as u64);
    }
    let purge_extend = option_get_clamp(MiOption::PurgeExtendDelay, 0, i64::MAX) as u64;
    subproc.set_purge_extend_delay_ms(purge_extend);
    subproc.set_secure_level(mi_core::secure_level_clamp(option_get(MiOption::Secure)));
    let guarded_rate = option_get_clamp(MiOption::GuardedSampleRate, 0, i64::MAX) as u64;
    subproc.set_eager_commit(option_is_enabled(MiOption::EagerCommit));
    subproc.set_arena_eager_commit(option_get(MiOption::ArenaEagerCommit));
    subproc.set_eager_commit_delay(
        option_get_clamp(MiOption::EagerCommitDelay, 0, isize::MAX as i64) as usize,
    );
    subproc.set_arena_purge_mult(
        option_get_clamp(MiOption::ArenaPurgeMult, 1, i64::MAX) as u64,
    );
    subproc.set_max_segment_reclaim(
        option_get_clamp(MiOption::MaxSegmentReclaim, 0, 100) as usize,
    );
    subproc.set_abandoned_reclaim_on_free(option_is_enabled(MiOption::AbandonedReclaimOnFree));
    subproc.set_target_segments_per_thread(
        option_get_clamp(MiOption::TargetSegmentsPerThread, 0, isize::MAX as i64) as usize,
    );
    let allow_large = option_is_enabled(MiOption::AllowLargeOsPages);
    subproc.set_allow_large_os_pages(allow_large);
    let allow_thp = allow_large || option_is_enabled(MiOption::AllowThp);
    subproc.set_allow_thp(allow_thp);
    subproc.os().set_allow_thp(allow_thp);
    subproc.os().set_os_tag(option_get(MiOption::OsTag) as i32);
    subproc
        .os()
        .set_retry_on_oom_ms(option_get_clamp(MiOption::RetryOnOom, 0, i64::MAX) as u64);
    subproc.set_use_numa_nodes(
        option_get_clamp(MiOption::UseNumaNodes, 0, isize::MAX as i64) as usize,
    );
    subproc.set_visit_abandoned(option_is_enabled(MiOption::VisitAbandoned));
    subproc.set_destroy_on_exit(option_is_enabled(MiOption::DestroyOnExit));
    subproc.set_purge_decommits(option_is_enabled(MiOption::PurgeDecommits));
    let mut seed = option_get(MiOption::GuardedSampleSeed) as u64;
    if seed == 0 && guarded_rate > 0 {
        let mut bytes = [0; 8];
        if subproc.os().fill_random(&mut bytes).is_ok() {
            seed = u64::from_ne_bytes(bytes);
        }
    }
    subproc.set_guarded_sample_seed(seed);
    subproc.set_guarded_sample_rate(guarded_rate);
    subproc.set_guarded_min(option_get_size(MiOption::GuardedMin));
    subproc.set_guarded_max(option_get_size(MiOption::GuardedMax));
    subproc.set_guarded_precise(option_is_enabled(MiOption::GuardedPrecise));
    let hwm = option_get_clamp(MiOption::HighWaterMarkBytes, 0, isize::MAX as i64) as usize;
    subproc.set_high_water_mark(hwm);
    let profile_period = option_get_clamp(MiOption::ProfileSamplePeriod, 0, i64::MAX) as u64;
    subproc.set_profile_sample_period(profile_period);
    subproc.set_abandoned_page_purge(option_is_enabled(MiOption::AbandonedPagePurge));
    subproc.set_disallow_os_alloc(option_is_enabled(MiOption::DisallowOsAlloc));
    subproc.set_disallow_arena_alloc(option_is_enabled(MiOption::DisallowArenaAlloc));
    let generic_collect = option_get_clamp(MiOption::GenericCollect, 0, i64::MAX) as u64;
    subproc.set_generic_collect_period(generic_collect);
    let arena_reserve_bytes = option_get_size(MiOption::ArenaReserve);
    let arena_reserve_slices = if arena_reserve_bytes == 0 {
        0
    } else {
        arena_reserve_bytes.div_ceil(mi_core::ARENA_SLICE_SIZE)
    };
    subproc.set_arena_reserve_slices(arena_reserve_slices);
}
