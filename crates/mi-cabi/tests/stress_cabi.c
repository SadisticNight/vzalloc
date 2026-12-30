#if !defined(_WIN32) && !defined(_POSIX_C_SOURCE)
#define _POSIX_C_SOURCE 200809L
#endif

#include <assert.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#else
#include <pthread.h>
#include <sched.h>
#endif

#include "mimalloc.h"
#include "mimalloc-stats.h"

#define ARRAY_LEN(arr) (sizeof(arr) / sizeof((arr)[0]))

static void check_cond(bool ok, const char* msg) {
    if (!ok) {
        fprintf(stderr, "FAIL: %s\n", msg);
        abort();
    }
}

static uint8_t pattern_byte(size_t tag, size_t idx) {
    return (uint8_t)(((tag * 131u) ^ (idx * 17u) ^ 0xA5u) & 0xFFu);
}

static void fill_pattern(void* ptr, size_t size, size_t tag) {
    uint8_t* bytes = (uint8_t*)ptr;
    for (size_t i = 0; i < size; ++i) {
        bytes[i] = pattern_byte(tag, i);
    }
}

static void verify_pattern(const void* ptr, size_t size, size_t tag, const char* ctx) {
    const uint8_t* bytes = (const uint8_t*)ptr;
    for (size_t i = 0; i < size; ++i) {
        if (bytes[i] != pattern_byte(tag, i)) {
            fprintf(stderr, "FAIL: pattern mismatch (%s) at offset %zu (got %u expected %u)\n",
                    ctx, i, (unsigned)bytes[i], (unsigned)pattern_byte(tag, i));
            abort();
        }
    }
}

static void verify_zeroed(const void* ptr, size_t size, const char* ctx) {
    const uint8_t* bytes = (const uint8_t*)ptr;
    for (size_t i = 0; i < size; ++i) {
        if (bytes[i] != 0u) {
            fprintf(stderr, "FAIL: non-zero byte (%s) at offset %zu: %u\n",
                    ctx, i, (unsigned)bytes[i]);
            abort();
        }
    }
}

static void test_boundaries_and_alignments(void) {
    static const size_t sizes[] = {
        0u, 1u, 8u, 9u, 16u, 24u, 64u, 65u, 1024u, 4096u, 16384u, 65536u, 1048576u
    };
    static const size_t aligns[] = {
        1u, 2u, 4u, 8u, 16u, 32u, 64u, 128u, 256u, 512u, 1024u, 2048u, 4096u
    };
    static const size_t offsets[] = { 0u, 8u, 16u, 24u };
    static const size_t at_sizes[] = { 32u, 1024u, 1048576u };
    static const size_t at_aligns[] = { 64u, 256u, 4096u };

    size_t tag = 1u;
    for (size_t si = 0; si < ARRAY_LEN(sizes); ++si) {
        const size_t sz = sizes[si];
        void* p = mi_malloc(sz);
        check_cond(p != NULL, "mi_malloc boundary returned NULL");
        check_cond(mi_usable_size(p) >= sz, "mi_usable_size < sz");
        check_cond(mi_is_in_heap_region(p), "mi_is_in_heap_region false for mi_malloc");
        check_cond(mi_heap_of(p) != NULL, "mi_heap_of NULL for mi_malloc");
        fill_pattern(p, sz, tag);
        verify_pattern(p, sz, tag, "boundary mi_malloc");
        mi_free(p);
        ++tag;

        for (size_t ai = 0; ai < ARRAY_LEN(aligns); ++ai) {
            const size_t al = aligns[ai];
            void* ap = mi_malloc_aligned(sz, al);
            check_cond(ap != NULL, "mi_malloc_aligned returned NULL");
            check_cond((((uintptr_t)ap) % al) == 0u, "mi_malloc_aligned alignment mismatch");
            check_cond(mi_usable_size(ap) >= sz, "mi_malloc_aligned usable_size < sz");
            check_cond(mi_is_in_heap_region(ap), "mi_is_in_heap_region false for aligned");
            check_cond(mi_heap_of(ap) != NULL, "mi_heap_of NULL for aligned");
            fill_pattern(ap, sz, tag);
            verify_pattern(ap, sz, tag, "boundary mi_malloc_aligned");
            mi_free(ap);
            ++tag;
        }
    }

    for (size_t si = 0; si < ARRAY_LEN(at_sizes); ++si) {
        const size_t sz = at_sizes[si];
        for (size_t ai = 0; ai < ARRAY_LEN(at_aligns); ++ai) {
            const size_t al = at_aligns[ai];
            for (size_t oi = 0; oi < ARRAY_LEN(offsets); ++oi) {
                const size_t off = offsets[oi];
                void* p = mi_malloc_aligned_at(sz, al, off);
                check_cond(p != NULL, "mi_malloc_aligned_at returned NULL");
                check_cond(((((uintptr_t)p) + off) % al) == 0u, "mi_malloc_aligned_at offset alignment mismatch");
                check_cond(mi_usable_size(p) >= sz, "mi_malloc_aligned_at usable_size < sz");
                check_cond(mi_is_in_heap_region(p), "mi_is_in_heap_region false for aligned_at");
                check_cond(mi_heap_of(p) != NULL, "mi_heap_of NULL for aligned_at");
                fill_pattern(p, sz, tag);
                verify_pattern(p, sz, tag, "mi_malloc_aligned_at");
                mi_free(p);
                ++tag;

                void* zp = mi_zalloc_aligned_at(sz, al, off);
                check_cond(zp != NULL, "mi_zalloc_aligned_at returned NULL");
                check_cond(((((uintptr_t)zp) + off) % al) == 0u, "mi_zalloc_aligned_at offset alignment mismatch");
                check_cond(mi_usable_size(zp) >= sz, "mi_zalloc_aligned_at usable_size < sz");
                verify_zeroed(zp, sz, "mi_zalloc_aligned_at");
                mi_free(zp);
            }
        }
    }
}

static void test_zero_growth_after_warmup(void) {
    static const size_t classes[] = { 16u, 32u, 64u, 128u, 256u, 512u, 1024u, 4096u };
    void* warmup[64];

    for (size_t ci = 0; ci < ARRAY_LEN(classes); ++ci) {
        const size_t sz = classes[ci];
        for (size_t j = 0; j < ARRAY_LEN(warmup); ++j) {
            warmup[j] = mi_malloc(sz);
            check_cond(warmup[j] != NULL, "warmup mi_malloc returned NULL");
            ((volatile uint8_t*)warmup[j])[0] = (uint8_t)(ci + j);
        }
        for (size_t j = 0; j < ARRAY_LEN(warmup); ++j) {
            mi_free(warmup[j]);
        }
    }

    mi_stats_t s0;
    memset(&s0, 0, sizeof(s0));
    mi_stats_merge();
    check_cond(mi_stats_get(sizeof(s0), &s0), "mi_stats_get s0 failed");

    for (size_t iter = 0; iter < 100000u; ++iter) {
        const size_t sz = classes[iter % ARRAY_LEN(classes)];
        void* p = mi_malloc(sz);
        check_cond(p != NULL, "post-warmup mi_malloc returned NULL");
        ((volatile uint8_t*)p)[0] = (uint8_t)(iter & 0xFFu);
        ((volatile uint8_t*)p)[sz - 1u] = (uint8_t)((iter >> 8u) & 0xFFu);
        mi_free(p);
    }

    mi_stats_t s1;
    memset(&s1, 0, sizeof(s1));
    mi_stats_merge();
    check_cond(mi_stats_get(sizeof(s1), &s1), "mi_stats_get s1 failed");

    check_cond(s1.pages.current <= s0.pages.current, "zero_growth_after_warmup: pages.current grew");
    check_cond(s1.reserved.current <= s0.reserved.current, "zero_growth_after_warmup: reserved.current grew");
}

#define PC_COUNT 20000u
#define ABANDON_THREADS 4u
#define ABANDON_PER_THREAD 64u

typedef struct pc_slot_s {
    void* ptr;
    size_t size;
    size_t tag;
} pc_slot_t;

static pc_slot_t g_pc_slots[PC_COUNT];
static atomic_size_t g_pc_produced = 0u;

static pc_slot_t g_abandoned_slots[ABANDON_THREADS * ABANDON_PER_THREAD];

static void yield_cpu(void) {
#if defined(_WIN32)
    SwitchToThread();
#else
    sched_yield();
#endif
}

static void run_producer(void) {
    static const size_t mix_sizes[] = { 16u, 32u, 64u, 128u, 256u, 512u, 1024u, 4096u };
    for (size_t i = 0; i < PC_COUNT; ++i) {
        const size_t sz = mix_sizes[i % ARRAY_LEN(mix_sizes)];
        void* p = mi_malloc(sz);
        check_cond(p != NULL, "producer mi_malloc returned NULL");
        fill_pattern(p, sz, i + 1000u);
        g_pc_slots[i].ptr = p;
        g_pc_slots[i].size = sz;
        g_pc_slots[i].tag = i + 1000u;
        atomic_store_explicit(&g_pc_produced, i + 1u, memory_order_release);
    }
}

static void run_consumer(void) {
    size_t consumed = 0u;
    while (consumed < PC_COUNT) {
        const size_t avail = atomic_load_explicit(&g_pc_produced, memory_order_acquire);
        if (consumed == avail) {
            yield_cpu();
            continue;
        }
        while (consumed < avail) {
            const pc_slot_t slot = g_pc_slots[consumed];
            verify_pattern(slot.ptr, slot.size, slot.tag, "producer-consumer");
            mi_free(slot.ptr);
            ++consumed;
        }
    }
}

static void run_abandon_worker(size_t tid) {
    static const size_t mix_sizes[] = { 24u, 64u, 256u, 1024u };
    const size_t base = tid * ABANDON_PER_THREAD;
    for (size_t i = 0; i < ABANDON_PER_THREAD; ++i) {
        const size_t sz = mix_sizes[(tid + i) % ARRAY_LEN(mix_sizes)];
        const size_t tag = 50000u + base + i;
        void* p = mi_malloc(sz);
        check_cond(p != NULL, "abandon worker mi_malloc returned NULL");
        fill_pattern(p, sz, tag);
        g_abandoned_slots[base + i].ptr = p;
        g_abandoned_slots[base + i].size = sz;
        g_abandoned_slots[base + i].tag = tag;
    }
}

#if defined(_WIN32)
static DWORD WINAPI win_producer_proc(LPVOID arg) {
    (void)arg;
    run_producer();
    return 0u;
}

static DWORD WINAPI win_consumer_proc(LPVOID arg) {
    (void)arg;
    run_consumer();
    return 0u;
}

static DWORD WINAPI win_abandon_proc(LPVOID arg) {
    const size_t tid = (size_t)(uintptr_t)arg;
    run_abandon_worker(tid);
    return 0u;
}
#else
static void* posix_producer_proc(void* arg) {
    (void)arg;
    run_producer();
    return NULL;
}

static void* posix_consumer_proc(void* arg) {
    (void)arg;
    run_consumer();
    return NULL;
}

static void* posix_abandon_proc(void* arg) {
    const size_t tid = (size_t)(uintptr_t)arg;
    run_abandon_worker(tid);
    return NULL;
}
#endif

static void test_multithreaded_and_abandoned(void) {
    atomic_store_explicit(&g_pc_produced, 0u, memory_order_relaxed);

#if defined(_WIN32)
    HANDLE prod = CreateThread(NULL, 0u, win_producer_proc, NULL, 0u, NULL);
    HANDLE cons = CreateThread(NULL, 0u, win_consumer_proc, NULL, 0u, NULL);
    check_cond(prod != NULL && cons != NULL, "CreateThread producer/consumer failed");
    WaitForSingleObject(prod, INFINITE);
    WaitForSingleObject(cons, INFINITE);
    CloseHandle(prod);
    CloseHandle(cons);

    HANDLE workers[ABANDON_THREADS];
    for (size_t t = 0; t < ABANDON_THREADS; ++t) {
        workers[t] = CreateThread(NULL, 0u, win_abandon_proc, (LPVOID)(uintptr_t)t, 0u, NULL);
        check_cond(workers[t] != NULL, "CreateThread abandon worker failed");
    }
    for (size_t t = 0; t < ABANDON_THREADS; ++t) {
        WaitForSingleObject(workers[t], INFINITE);
        CloseHandle(workers[t]);
    }
#else
    pthread_t prod;
    pthread_t cons;
    check_cond(pthread_create(&prod, NULL, posix_producer_proc, NULL) == 0, "pthread_create producer failed");
    check_cond(pthread_create(&cons, NULL, posix_consumer_proc, NULL) == 0, "pthread_create consumer failed");
    check_cond(pthread_join(prod, NULL) == 0, "pthread_join producer failed");
    check_cond(pthread_join(cons, NULL) == 0, "pthread_join consumer failed");

    pthread_t workers[ABANDON_THREADS];
    for (size_t t = 0; t < ABANDON_THREADS; ++t) {
        check_cond(pthread_create(&workers[t], NULL, posix_abandon_proc, (void*)(uintptr_t)t) == 0,
                   "pthread_create abandon worker failed");
    }
    for (size_t t = 0; t < ABANDON_THREADS; ++t) {
        check_cond(pthread_join(workers[t], NULL) == 0, "pthread_join abandon worker failed");
    }
#endif

    for (size_t i = 0; i < ABANDON_THREADS * ABANDON_PER_THREAD; ++i) {
        const pc_slot_t slot = g_abandoned_slots[i];
        verify_pattern(slot.ptr, slot.size, slot.tag, "abandoned block");
        mi_free(slot.ptr);
    }

    for (size_t i = 0; i < 64u; ++i) {
        void* p = mi_malloc(256u);
        check_cond(p != NULL, "reclaim trigger mi_malloc returned NULL");
        ((volatile uint8_t*)p)[0] = (uint8_t)i;
        mi_free(p);
    }
    mi_collect(true);
}

static void test_spike_64mib_and_purge(void) {
    enum { SPIKE_BLOCKS = 1024 };
    const size_t block_size = 65536u;
    void* blocks[SPIKE_BLOCKS];

    for (size_t i = 0; i < (size_t)SPIKE_BLOCKS; ++i) {
        blocks[i] = mi_malloc(block_size);
        check_cond(blocks[i] != NULL, "spike 64 MiB mi_malloc returned NULL");
        memset(blocks[i], (int)((i & 0x7Fu) + 1u), block_size);
        ((volatile uint8_t*)blocks[i])[0] = (uint8_t)(i & 0xFFu);
    }

    size_t peak_rss = 0u;
    size_t peak_commit = 0u;
    mi_process_info(NULL, NULL, NULL, &peak_rss, NULL, &peak_commit, NULL, NULL);

    for (size_t i = 0; i < (size_t)SPIKE_BLOCKS; ++i) {
        mi_free(blocks[i]);
    }
    mi_collect(true);

    size_t rest_rss = 0u;
    size_t rest_commit = 0u;
    mi_process_info(NULL, NULL, NULL, &rest_rss, NULL, &rest_commit, NULL, NULL);

    const size_t min_drop = 32u * 1024u * 1024u;
    check_cond(peak_rss >= min_drop, "spike peak_rss unexpectedly small");
    check_cond(rest_rss + min_drop <= peak_rss, "spike RSS did not drop by at least 32 MiB after mi_collect(true)");
    if (peak_commit > 0u) {
        check_cond(rest_commit < peak_commit, "spike commit did not drop after mi_collect(true)");
    }
}

int main(void) {
    test_boundaries_and_alignments();
    test_zero_growth_after_warmup();
    test_multithreaded_and_abandoned();
    test_spike_64mib_and_purge();
    puts("stress_cabi ok");
    return 0;
}
