#include <assert.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "mimalloc-override.h"
#include "mimalloc-stats.h"

_Static_assert(MI_MALLOC_VERSION == 373, "MI_MALLOC_VERSION must be 373");
_Static_assert(MI_STAT_VERSION == 1, "MI_STAT_VERSION must be 1");
_Static_assert(MI_STAT_BIN_COUNT == 74, "MI_STAT_BIN_COUNT must be 74");
_Static_assert(_mi_option_last == 38, "_mi_option_last must be 38");

_Static_assert(sizeof(mi_stat_count_t) == 24, "mi_stat_count_t size");
_Static_assert(sizeof(mi_stat_counter_t) == 8, "mi_stat_counter_t size");
_Static_assert(offsetof(mi_stats_t, pages) == 2 * sizeof(size_t), "pages offset");
_Static_assert(offsetof(mi_stats_t, mmap_calls) == 2 * sizeof(size_t) + 18 * 24, "mmap_calls offset");
_Static_assert(offsetof(mi_stats_t, malloc_bins) == 2 * sizeof(size_t) + 18 * 24 + 14 * 8, "malloc_bins offset");
_Static_assert(
    offsetof(mi_stats_t, page_bins) == 2 * sizeof(size_t) + 18 * 24 + 14 * 8 + MI_STAT_BIN_COUNT * 24,
    "page_bins offset"
);
_Static_assert(
    sizeof(mi_stats_t) == 2 * sizeof(size_t) + 18 * 24 + 14 * 8 + 2 * MI_STAT_BIN_COUNT * 24,
    "mi_stats_t size"
);
_Static_assert(sizeof(mi_heap_area_t) == 6 * sizeof(void*) + 8, "mi_heap_area_t size");

int main(void) {
    void* p = malloc(128);
    assert(p != NULL);
    assert(mi_is_in_heap_region(p));
    assert(mi_heap_of(p) != NULL);

    mi_stats_t st;
    memset(&st, 0, sizeof(st));
    assert(mi_stats_get(sizeof(st), &st));
    assert(st.version == MI_STAT_VERSION);
    assert(st.size == sizeof(st));

    assert(!mi_arena_contains(0, p));
    free(p);
    puts("abi_strict_c ok");
    return 0;
}
