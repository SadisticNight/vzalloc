#ifdef _WIN32
#include <windows.h>
#else
#define _GNU_SOURCE
#include <sys/mman.h>
#endif
#include "mimalloc.h"
#include "mimalloc-stats.h"
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef struct visit_ctx_s {
    size_t areas;
    size_t blocks;
    size_t max_area_used;
    int expected_tag;
} visit_ctx_t;

static bool count_visit(const mi_heap_t* heap, const mi_heap_area_t* area,
                        void* p, size_t n, void* arg) {
    (void)heap;
    visit_ctx_t* ctx = (visit_ctx_t*)arg;
    assert(area->used >= 1);
    assert(area->block_size >= n);
    if (ctx->expected_tag >= 0) {
        assert(area->heap_tag == ctx->expected_tag);
    }
    if (p == NULL) {
        ctx->areas++;
        if (area->used > ctx->max_area_used) {
            ctx->max_area_used = area->used;
        }
    } else {
        ctx->blocks++;
    }
    return true;
}

int main(void) {
    assert(mi_version() == 373);
    assert(mi_option_is_enabled(mi_option_allow_thp));

    // 1. Native lock-free mi_heap_t: multiple same-size blocks share ONE real mi_heap_area_t.
    mi_heap_t* h = mi_heap_new();
    assert(h != NULL);
    void* items[16];
    for (int i = 0; i < 16; ++i) {
        items[i] = mi_heap_malloc(h, 64);
        assert(items[i] != NULL);
        assert(mi_heap_of(items[i]) == h);
        memset(items[i], i + 1, 64);
    }
    assert(mi_heap_of(&items) == NULL);
    visit_ctx_t ctx = {0, 0, 0, 0};
    assert(mi_heap_visit_blocks(h, true, count_visit, &ctx));
    assert(ctx.areas == 1);
    assert(ctx.blocks == 16);
    assert(ctx.max_area_used == 16);
    for (int i = 0; i < 16; ++i) {
        mi_free(items[i]);
    }
    mi_heap_destroy(h);

    // 2. Isolated mi_subproc_new + mi_subproc_add_current_thread + abandoned visit.
    mi_subproc_id_t sp = mi_subproc_new();
    assert(sp != NULL);
    mi_subproc_add_current_thread(sp);

    mi_heap_t* sp_heap = mi_heap_new_ex(33, false, 0);
    assert(sp_heap != NULL);
    void* sp_blk = mi_heap_malloc(sp_heap, 128);
    assert(sp_blk != NULL);
    memset(sp_blk, 0x7A, 128);
    mi_heap_delete(sp_heap); // abandons sp_heap's page to `sp`

    visit_ctx_t ab_ctx = {0, 0, 0, 33};
    assert(mi_abandoned_visit_blocks(sp, 33, true, count_visit, &ab_ctx));
    assert(ab_ctx.areas >= 1);
    assert(ab_ctx.blocks >= 1);

    mi_subproc_add_current_thread(mi_subproc_main());
    mi_free(sp_blk); // cross-subproc free back into `sp`'s page!
    mi_subproc_delete(sp);

    // 3. Real 64 KiB-aligned 1 MiB donated arena -> native Arena + Theap pages.
#ifdef _WIN32
    void* raw_arena = VirtualAlloc(NULL, 1024 * 1024, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
#else
    void* raw_arena = mmap(NULL, 1024 * 1024, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (raw_arena == MAP_FAILED) raw_arena = NULL;
#endif
    assert(raw_arena != NULL);
    mi_arena_id_t aid = 0;
    assert(mi_manage_os_memory_ex(raw_arena, 1024 * 1024, true, false, true, -1, true, &aid));
    assert(aid > 0 && aid < 1000); // real Subproc Arena ID, not tiny fallback
    size_t a_bytes = 0;
    assert(mi_arena_area(aid, &a_bytes) == raw_arena && a_bytes == 1024 * 1024);

    mi_heap_t* ah = mi_heap_new_in_arena(aid);
    assert(ah != NULL);
    void* a1 = mi_heap_malloc(ah, 256);
    void* a2 = mi_heap_malloc(ah, 256);
    assert(a1 != NULL && a2 != NULL);
    assert((uintptr_t)a1 >= (uintptr_t)raw_arena && (uintptr_t)a1 < (uintptr_t)raw_arena + 1024 * 1024);
    assert((uintptr_t)a2 >= (uintptr_t)raw_arena && (uintptr_t)a2 < (uintptr_t)raw_arena + 1024 * 1024);
    assert(mi_arena_contains(aid, a1));
    assert(!mi_arena_contains(aid, &aid));
    mi_heap_destroy(ah);

    // 4. Small _aligned_at with non-multiple offset lands in normal bins (zero huge allocs).
    mi_stats_t s0, s1;
    assert(mi_stats_get(sizeof(s0), &s0));
    void* at_ptrs[8];
    for (int i = 0; i < 8; ++i) {
        at_ptrs[i] = mi_malloc_aligned_at(48, 64, 8);
        assert(at_ptrs[i] != NULL);
        assert(((uintptr_t)at_ptrs[i] + 8) % 64 == 0);
        assert(mi_usable_size(at_ptrs[i]) >= 48);
        memset(at_ptrs[i], 0x3C, 48);
    }
    assert(mi_stats_get(sizeof(s1), &s1));
    assert(s1.malloc_huge.total == s0.malloc_huge.total);
    for (int i = 0; i < 8; ++i) {
        mi_free(at_ptrs[i]);
    }

    // 5. Options: purge_delay = -1, threadpool hint, and collect_reduce.
    long prev_delay = mi_option_get(mi_option_purge_delay);
    mi_option_set(mi_option_purge_delay, -1);
    mi_thread_set_in_threadpool();
    void* tp = mi_malloc(256);
    assert(tp != NULL);
    mi_free(tp);
    mi_collect_reduce(0);
    mi_option_set(mi_option_purge_delay, prev_delay);

    puts("unified_heaps ok");
    return 0;
}
