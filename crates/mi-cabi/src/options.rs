//! C ABI runtime options (`mi_option_*`) delegating all 37 `mi_option_t` IDs to `mi_alloc`.

use mi_alloc::MiOption;

use super::*;

const fn to_mi_option(id: c_int) -> Option<MiOption> {
    Some(match id {
        0 => MiOption::ShowErrors,
        1 => MiOption::ShowStats,
        2 => MiOption::Verbose,
        3 => MiOption::EagerCommit,
        4 => MiOption::DeprecatedEagerRegionCommit,
        5 => MiOption::PurgeDecommits,
        6 => MiOption::AllowLargeOsPages,
        7 => MiOption::ReserveHugeOsPages,
        8 => MiOption::ReserveHugeOsPagesAt,
        9 => MiOption::ReserveOsMemory,
        10 => MiOption::DeprecatedSegmentCache,
        11 => MiOption::DeprecatedPageReset,
        12 => MiOption::AbandonedPagePurge,
        13 => MiOption::EagerCommitDelay,
        14 => MiOption::DeprecatedSegmentReset,
        15 => MiOption::PurgeDelay,
        16 => MiOption::UseNumaNodes,
        17 => MiOption::DisallowOsAlloc,
        18 => MiOption::OsTag,
        19 => MiOption::MaxErrors,
        20 => MiOption::MaxWarnings,
        21 => MiOption::MaxSegmentReclaim,
        22 => MiOption::DestroyOnExit,
        23 => MiOption::ArenaReserve,
        24 => MiOption::ArenaPurgeMult,
        25 => MiOption::ArenaEagerCommit,
        26 => MiOption::AbandonedReclaimOnFree,
        27 => MiOption::DisallowArenaAlloc,
        28 => MiOption::RetryOnOom,
        29 => MiOption::VisitAbandoned,
        30 => MiOption::GuardedMin,
        31 => MiOption::GuardedMax,
        32 => MiOption::GuardedPrecise,
        33 => MiOption::GuardedSampleRate,
        34 => MiOption::GuardedSampleSeed,
        35 => MiOption::TargetSegmentsPerThread,
        36 => MiOption::GenericCollect,
        37 => MiOption::AllowThp,
        _ => return None,
    })
}

fn c_long_to_i64(value: c_long) -> i64 {
    #[cfg(any(windows, target_pointer_width = "32"))]
    let value = i64::from(value);
    value
}

#[no_mangle]
pub extern "C" fn mi_option_get(option: c_int) -> c_long {
    let Some(o) = to_mi_option(option) else {
        return 0;
    };
    tls_get_option(o) as c_long
}

#[no_mangle]
pub extern "C" fn mi_option_get_clamp(option: c_int, min: c_long, max: c_long) -> c_long {
    let val = mi_option_get(option);
    if val < min {
        min
    } else if val > max {
        max
    } else {
        val
    }
}

#[no_mangle]
pub extern "C" fn mi_option_get_size(option: c_int) -> usize {
    let Some(o) = to_mi_option(option) else {
        return 0;
    };
    tls_get_option_size(o)
}

#[no_mangle]
pub extern "C" fn mi_option_is_enabled(option: c_int) -> bool {
    mi_option_get(option) != 0
}

#[no_mangle]
pub extern "C" fn mi_option_enable(option: c_int) {
    mi_option_set(option, 1);
}

#[no_mangle]
pub extern "C" fn mi_option_disable(option: c_int) {
    mi_option_set(option, 0);
}

#[no_mangle]
pub extern "C" fn mi_option_set(option: c_int, value: c_long) {
    if let Some(o) = to_mi_option(option) {
        tls_set_option(o, c_long_to_i64(value));
    }
}

#[no_mangle]
pub extern "C" fn mi_option_set_default(option: c_int, value: c_long) {
    if let Some(o) = to_mi_option(option) {
        tls_set_option_default(o, c_long_to_i64(value));
    }
}

#[no_mangle]
pub extern "C" fn mi_option_set_enabled(option: c_int, enable: bool) {
    mi_option_set(option, if enable { 1 } else { 0 });
}

#[no_mangle]
pub extern "C" fn mi_option_set_enabled_default(option: c_int, enable: bool) {
    mi_option_set_default(option, if enable { 1 } else { 0 });
}

#[no_mangle]
pub extern "C" fn mi_options_print() {
    let mut s = std::string::String::new();
    let _ = tls_format_options(&mut s);
    crate::process::write_default_output(&s);
}
