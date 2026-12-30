#include <cassert>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <vector>

#include "mimalloc-new-delete.h"
#include "mimalloc-stats.h"

static_assert(MI_MALLOC_VERSION == 373, "MI_MALLOC_VERSION must be 373");
static_assert(MI_STAT_VERSION == 1, "MI_STAT_VERSION must be 1");
static_assert(MI_STAT_BIN_COUNT == 74, "MI_STAT_BIN_COUNT must be 74");
static_assert(_mi_option_last == 38, "_mi_option_last must be 38");
static_assert(sizeof(mi_stat_count_t) == 24, "mi_stat_count_t size");
static_assert(sizeof(mi_stat_counter_t) == 8, "mi_stat_counter_t size");
static_assert(
    sizeof(mi_stats_t) == 2 * sizeof(std::size_t) + 18 * 24 + 14 * 8 + 2 * MI_STAT_BIN_COUNT * 24,
    "mi_stats_t size"
);
static_assert(sizeof(mi_heap_area_t) == 6 * sizeof(void*) + 8, "mi_heap_area_t size");

int main() {
    int* p = new int(99);
    assert(p != nullptr && *p == 99);
    assert(mi_is_in_heap_region(p));
    assert(mi_heap_of(p) != nullptr);
    delete p;

    std::vector<int, mi_stl_allocator<int>> vec;
    vec.push_back(1);
    vec.push_back(2);
    assert(vec.size() == 2 && mi_is_in_heap_region(vec.data()));

    mi_heap_t* hp = mi_heap_new();
    assert(hp != nullptr);
    {
        std::vector<int, mi_heap_stl_allocator<int>> hvec((mi_heap_stl_allocator<int>(hp)));
        hvec.push_back(42);
        assert(mi_heap_of(hvec.data()) == hp);
    }
    mi_heap_destroy(hp);

    mi_stats_t st;
    std::memset(&st, 0, sizeof(st));
    assert(mi_stats_get(sizeof(st), &st));
    assert(st.version == MI_STAT_VERSION);

    std::puts("abi_strict_cpp ok");
    return 0;
}
