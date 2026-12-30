#include "mimalloc.h"
#include <assert.h>
#include <stdint.h>
#include <string.h>

static void count_output(const char *msg, void *ctx) {
    *(size_t *)ctx += strlen(msg);
}

static void check_extensions(void) {
    assert(mi_version() == MI_MALLOC_VERSION);
    assert(!mi_is_in_heap_region(NULL));
    long delay = mi_option_get(mi_option_purge_delay);
    mi_option_set(mi_option_purge_delay, 123);
    assert(mi_option_get((mi_option_t)15) == 123);
    mi_option_set(mi_option_purge_delay, delay);
    assert(!mi_strdup(NULL));
#if defined(_WIN32) || defined(__linux__)
    char path[4096];
    char *cwd = mi_realpath(".", NULL);
    assert(cwd && mi_realpath(".", path) == path && !strcmp(cwd, path));
    mi_free(cwd);
#endif
    char raw[3] = {'a', 'b', 'c'};
    char *s = mi_strndup(raw, sizeof raw);
    assert(s && !strcmp(s, "abc"));
    char *copy = mi_strdup(s);
    mi_free(s);
    assert(copy && !strcmp(copy, "abc"));
    mi_free(copy);
    assert(!mi_malloc_aligned_at(1, 3, 1));
    assert(!mi_calloc_aligned_at(SIZE_MAX, 2, 64, 1));
    for (size_t a = 1; a <= 4096; a *= 2) {
        unsigned char *p = mi_calloc_aligned_at(3, 7, a, 3);
        assert(p && ((uintptr_t)p + 3) % a == 0 && mi_is_in_heap_region(p));
        for (size_t i = 0; i < 21; i++) assert(!p[i]);
        p[0] = 42;
        assert(!mi_recalloc_aligned_at(p, SIZE_MAX, 2, a, 5));
        p = mi_rezalloc_aligned_at(p, 8193, a, 5);
        assert(p && ((uintptr_t)p + 5) % a == 0 && p[0] == 42 && !p[8192]);
        p = mi_realloc_aligned_at(p, 31, a, 7);
        assert(p && ((uintptr_t)p + 7) % a == 0 && p[0] == 42);
        mi_free(p);
    }
    size_t bytes = 0;
    mi_stats_merge();
    mi_stats_print_out(count_output, &bytes);
    assert(bytes > 0);
}

int main(void) {
    check_extensions();
    mi_free(NULL);
    assert(mi_usable_size(NULL) == 0);
    assert(!mi_calloc(SIZE_MAX, 2));
    assert(!mi_malloc_aligned(1, 3));
    void *empty = mi_malloc(0);
    assert(empty);
    mi_free(empty);
    for (size_t n = 0; n <= 1024; ++n) {
        void *blocks[4] = {mi_malloc(n), mi_malloc_small(n), mi_zalloc(n), mi_zalloc_small(n)};
        for (size_t i = 0; i < 4; ++i) {
            assert(blocks[i] && (uintptr_t)blocks[i] % 16 == 0);
            assert(mi_usable_size(blocks[i]) == mi_good_size(n));
            if (i >= 2) {
                for (size_t j = 0; j < n; ++j) assert(((unsigned char *)blocks[i])[j] == 0);
            }
            memset(blocks[i], 42, n);
            mi_free(blocks[i]);
        }
    }
    unsigned char *z = mi_realloc(mi_malloc(32), 0);
    assert(z && z[0] == 0);
    mi_free(z);
    mi_free(mi_reallocf(mi_malloc(16), 0));
    unsigned char *p = mi_calloc(7, 13);
    assert(p && (uintptr_t)p % 16 == 0 && mi_usable_size(p) >= 91);
    for (size_t i = 0; i < 91; ++i) assert(!p[i]);
    memset(p, 42, 91);
    assert(!mi_reallocn(p, SIZE_MAX, 2));
    p = mi_realloc(p, 8193);
    assert(p);
    for (size_t i = 0; i < 91; ++i) assert(p[i] == 42);
    mi_free(p);
    for (size_t a = 1; a <= 4096; a *= 2) {
        p = mi_zalloc_aligned(123, a);
        assert(p && (uintptr_t)p % a == 0);
        size_t old = mi_usable_size(p);
        p[0] = 11;
        p = mi_rezalloc_aligned(p, 2000000, a);
        assert(p && (uintptr_t)p % a == 0 && p[0] == 11);
        for (size_t i = old; i < 2000000; ++i) assert(!p[i]);
        mi_free_aligned(p, a);
    }
    mi_collect(true);
    return 0;
}


